//! Relationship discovery: foreign keys declared by the source, and foreign-key
//! edges inferred between profiled tables.
//!
//! Inference is a port of the TypeScript implementation's
//! `src/core/discovery/relationships.ts`, with the same candidate order,
//! pruning, floors, best-target selection and dedupe; the error rule is
//! documented on the [`intelligence`](super) module.
//!
//! A declared foreign key of one column between two profiled tables is a
//! relationship of kind [`RelationshipKind::Declared`]: its confidence is
//! [`DECLARED_CONFIDENCE`], its signals are measured as evidence only, and it
//! never passes through the floors, the pruning, the best-target selection or
//! the dedupe of inference.
//! Inference runs unchanged beside it, as if no key were declared, reusing the
//! overlap measured for a declared key; then an inferred edge between the two
//! columns of a declared key, in either direction, is dropped, so no column
//! pair is reported twice and a declared key still takes the place of its
//! foreign column's best inferred target.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::time::SystemTime;

use super::profile::{ColumnProfile, Observation, ObservationKind, TableProfile};
use super::signals::{
    NAME_SIMILARITY_FLOOR, OVERLAP_FLOOR, STRONG_NAME_SIMILARITY, Signals, cardinality_shape_score,
    confidence, is_id_like, is_type_compatible, kind_match_score, name_similarity,
    type_match_score,
};
use super::sql;
use crate::connector::Connection;
use crate::error::{Error, Result};
use crate::ident::TableId;
use crate::metadata::{Constraint, TableMetadata};
use crate::stream::QueryOptions;

/// The minimum confidence for an inferred edge to be reported.
pub const CONFIDENCE_FLOOR: u32 = 50;

/// The confidence of every declared relationship: the source states it, so it
/// is not scored.
pub const DECLARED_CONFIDENCE: u32 = 100;

/// The start of the message of the [`Error::Routing`] that refuses discovery
/// over more than one source.
pub const CROSS_SOURCE_REFUSAL: &str = "cross-source discovery is out of scope until Phase 8";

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

/// The cardinality of a relationship.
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

/// Whether the source declares a relationship or discovery infers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationshipKind {
    /// A foreign key the source declares.
    Declared,
    /// An edge inferred from the profiles and the value overlap, or stated by
    /// a verdicts override.
    Inferred,
}

impl RelationshipKind {
    /// `declared` or `inferred`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Inferred => "inferred",
        }
    }
}

/// Where a relationship comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Provenance {
    /// A foreign-key constraint of the source.
    Constraint {
        /// The constraint name, when the source declares one.
        name: Option<String>,
    },
    /// Inference from the profiles and the value overlap.
    Inference,
    /// An override of a verdicts document.
    Override,
}

impl Provenance {
    /// `constraint`, `inference` or `override`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Constraint { .. } => "constraint",
            Self::Inference => "inference",
            Self::Override => "override",
        }
    }
}

/// A foreign-key relationship, directed from the referencing column to the
/// referenced key.
#[derive(Debug, Clone, PartialEq)]
pub struct Relationship {
    /// The referencing (foreign) column.
    pub from: Endpoint,
    /// The referenced (key) column.
    pub to: Endpoint,
    /// The confidence from 0 to 100: [`DECLARED_CONFIDENCE`] for a declared
    /// relationship, and otherwise [`confidence`] of the signals or the
    /// confidence an override states.
    pub confidence: u32,
    /// The cardinality.
    pub cardinality: Cardinality,
    /// The signals: what the confidence of an inferred relationship is
    /// computed from, and evidence only for a declared one.
    pub signals: Signals,
    /// Whether the source declares the relationship or it is inferred.
    pub kind: RelationshipKind,
    /// Where the relationship comes from.
    pub provenance: Provenance,
    /// When the relationship was observed, as the caller of discovery gives
    /// it.
    pub observed_at: SystemTime,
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

/// What [`discover_relationships`] found.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Discovery {
    /// The declared and the inferred relationships, by confidence descending,
    /// then by key ascending.
    pub relationships: Vec<Relationship>,
    /// What discovery could not report: a composite foreign key, a foreign
    /// key with an endpoint that has no profile, and a table whose bare name
    /// another profiled table has.
    pub observations: Vec<Observation>,
}

/// The number of rows a profile's statistics describe: the sample size of a
/// sampled table, and the row count of a table read whole.
fn rows_read(table: &TableProfile) -> u64 {
    table.sample_size.unwrap_or(table.row_count)
}

/// A column is a key candidate when it is unique in the rows its table's
/// profile describes and it has no NULL.
fn is_key_candidate(column: &ColumnProfile, table: &TableProfile) -> bool {
    is_unique(column, table) && column.null_count == 0
}

/// A column is unique when the rows its table's profile describes are not
/// empty and its distinct count equals their number: the row count of a table
/// read whole, and the sample size of a sampled one.
fn is_unique(column: &ColumnProfile, table: &TableProfile) -> bool {
    let rows = rows_read(table);
    rows > 0 && column.distinct_count == rows
}

/// A pair of columns whose value overlap is measured: an inferred candidate
/// that survived pruning, or the two columns of a declared foreign key.
struct Pair<'a> {
    key_table: &'a TableProfile,
    key_column: &'a ColumnProfile,
    foreign_table: &'a TableProfile,
    foreign_column: &'a ColumnProfile,
    name_score: f64,
}

impl Pair<'_> {
    fn from(&self) -> Endpoint {
        Endpoint {
            table: self.foreign_table.table.clone(),
            column: self.foreign_column.name.clone(),
        }
    }

    fn to(&self) -> Endpoint {
        Endpoint {
            table: self.key_table.table.clone(),
            column: self.key_column.name.clone(),
        }
    }

    /// Whether the foreign column is unique.
    fn foreign_unique(&self) -> bool {
        is_unique(self.foreign_column, self.foreign_table)
    }

    /// The type match of the two columns: by declared type when both have
    /// one, and by kind otherwise.
    fn type_match(&self) -> f64 {
        let foreign = self.foreign_column;
        let key = self.key_column;
        match (
            foreign.declared_type.as_deref(),
            key.declared_type.as_deref(),
        ) {
            (Some(foreign_type), Some(key_type)) => {
                type_match_score(foreign_type, key_type, foreign.kind, key.kind)
            }
            _ => kind_match_score(foreign.kind, key.kind),
        }
    }

    /// The cardinality: one-to-one when the foreign column is unique.
    fn cardinality(&self) -> Cardinality {
        if self.foreign_unique() {
            Cardinality::OneToOne
        } else {
            Cardinality::ManyToOne
        }
    }
}

/// A declared foreign key of one column between two profiled tables.
struct DeclaredKey<'a> {
    pair: Pair<'a>,
    name: Option<String>,
}

/// Discovers the relationships between `profiles`: the foreign keys `tables`
/// declare, and the edges inferred from the profiles, measuring value overlap
/// with one statement per pair on `connection` with `options`.
///
/// `tables` are the metadata of the source, whose foreign-key constraints are
/// read; a table of `tables` without a profile is not related, and a declared
/// key that names one is an observation.
/// Every relationship is stamped with `observed_at`.
/// The relationships are ordered by confidence descending, then by key
/// ascending; see [`Discovery`].
///
/// Tables and profiles of more than one source are refused with
/// [`Error::Routing`] before any statement, since cross-source discovery is out
/// of scope until Phase 8.
/// Every other error is returned unchanged; see the [`intelligence`](super)
/// module.
pub fn discover_relationships<'a>(
    connection: &mut (impl Connection + ?Sized),
    tables: impl IntoIterator<Item = &'a TableMetadata>,
    profiles: &[TableProfile],
    options: &QueryOptions,
    observed_at: SystemTime,
) -> Result<Discovery> {
    let tables: Vec<&TableMetadata> = tables.into_iter().collect();
    refuse_cross_source(&tables, profiles)?;

    let mut observations = ambiguous_names(profiles);
    let declared = declared_keys(&tables, profiles, &mut observations);

    let mut relationships = Vec::with_capacity(declared.len());
    let mut measured: HashMap<(Endpoint, Endpoint), f64> = HashMap::new();
    let mut declared_pairs = HashSet::new();
    for DeclaredKey { pair, name } in declared {
        let overlap = measure_overlap(connection, &pair, options)?;
        measured.insert((pair.from(), pair.to()), overlap);
        let signals = Signals {
            value_overlap: overlap,
            name_similarity: pair.name_score,
            type_match: pair.type_match(),
            cardinality_shape: cardinality_shape_score(
                is_unique(pair.key_column, pair.key_table),
                pair.foreign_unique(),
            ),
        };
        declared_pairs.insert((pair.from(), pair.to()));
        declared_pairs.insert((pair.to(), pair.from()));
        relationships.push(Relationship {
            from: pair.from(),
            to: pair.to(),
            confidence: DECLARED_CONFIDENCE,
            cardinality: pair.cardinality(),
            signals,
            kind: RelationshipKind::Declared,
            provenance: Provenance::Constraint { name },
            observed_at,
        });
    }

    let mut edges = Vec::new();
    for candidate in candidates(profiles) {
        // The overlap of a declared key's columns is measured once.
        let overlap = match measured.get(&(candidate.from(), candidate.to())) {
            Some(&overlap) => overlap,
            None => measure_overlap(connection, &candidate, options)?,
        };
        if overlap < OVERLAP_FLOOR {
            continue;
        }

        let signals = Signals {
            value_overlap: overlap,
            name_similarity: candidate.name_score,
            type_match: candidate.type_match(),
            cardinality_shape: cardinality_shape_score(true, candidate.foreign_unique()),
        };
        let score = confidence(&signals);
        if score < CONFIDENCE_FLOOR {
            continue;
        }

        edges.push(Relationship {
            from: candidate.from(),
            to: candidate.to(),
            confidence: score,
            // The shape is 0.8, one-to-one, exactly when the foreign column is
            // unique, since the key column always is.
            cardinality: candidate.cardinality(),
            signals,
            kind: RelationshipKind::Inferred,
            provenance: Provenance::Inference,
            observed_at,
        });
    }

    // Inference runs whole, as if no key were declared, so a declared key
    // still wins the best target of its foreign column; then an inferred edge
    // between the columns of a declared key, in either direction, is dropped.
    relationships.extend(
        dedupe_mirrored(best_per_foreign_column(edges))
            .into_iter()
            .filter(|edge| !declared_pairs.contains(&(edge.from.clone(), edge.to.clone()))),
    );
    relationships.sort_by(|a, b| {
        b.confidence
            .cmp(&a.confidence)
            .then_with(|| a.key().cmp(&b.key()))
    });
    Ok(Discovery {
        relationships,
        observations,
    })
}

/// Refuses `tables` and `profiles` that name more than one source with
/// [`Error::Routing`], naming the sources by their source names.
fn refuse_cross_source(tables: &[&TableMetadata], profiles: &[TableProfile]) -> Result<()> {
    let sources: BTreeSet<&str> = tables
        .iter()
        .map(|table| &table.id)
        .chain(profiles.iter().map(|profile| &profile.table))
        .map(|table| table.schema().source().as_str())
        .collect();
    if sources.len() > 1 {
        let names: Vec<String> = sources.iter().map(|name| format!("`{name}`")).collect();
        return Err(Error::routing(format!(
            "{CROSS_SOURCE_REFUSAL}; the tables come from the sources {}",
            names.join(", ")
        )));
    }
    Ok(())
}

/// An observation for every profiled table whose bare name an earlier
/// profiled table has, naming both.
fn ambiguous_names(profiles: &[TableProfile]) -> Vec<Observation> {
    let mut first: HashMap<&str, &TableId> = HashMap::new();
    let mut observations = Vec::new();
    for profile in profiles {
        let table = &profile.table;
        match first.get(table.name()) {
            Some(earlier) => observations.push(Observation {
                table: table.clone(),
                column: None,
                kind: ObservationKind::AmbiguousTableName,
                reason: format!(
                    "the tables {} and {} share the bare name `{}`, which relationship keys \
                     use, so their keys cannot tell them apart",
                    qualified(earlier),
                    qualified(table),
                    table.name()
                ),
            }),
            None => {
                first.insert(table.name(), table);
            }
        }
    }
    observations
}

/// `schema.table`, unquoted, for a message.
fn qualified(table: &TableId) -> String {
    format!("{}.{}", table.schema().name(), table.name())
}

/// The declared foreign keys of `tables` that are relationships, in table and
/// constraint order, without a repeated column pair; every other declared
/// foreign key adds an observation to `observations`.
fn declared_keys<'a>(
    tables: &[&TableMetadata],
    profiles: &'a [TableProfile],
    observations: &mut Vec<Observation>,
) -> Vec<DeclaredKey<'a>> {
    let profile_of = |table: &TableId| profiles.iter().find(|profile| profile.table == *table);
    let column_of = |profile: &'a TableProfile, name: &str| {
        profile.columns.iter().find(|column| column.name == name)
    };

    let mut keys: Vec<DeclaredKey<'a>> = Vec::new();
    for table in tables {
        for constraint in &table.constraints {
            let Constraint::ForeignKey {
                name,
                columns,
                referenced_table,
                referenced_columns,
            } = constraint
            else {
                continue;
            };
            let described = describe_foreign_key(
                name.as_deref(),
                columns,
                referenced_table,
                referenced_columns,
            );
            let (Some(column), Some(referenced_column), 1, 1) = (
                columns.first(),
                referenced_columns.first(),
                columns.len(),
                referenced_columns.len(),
            ) else {
                observations.push(Observation {
                    table: table.id.clone(),
                    column: None,
                    kind: ObservationKind::CompositeForeignKey,
                    reason: format!(
                        "{described} has more than one column; only a foreign key of one \
                         column is reported as a relationship"
                    ),
                });
                continue;
            };

            let unprofiled = |what: String| Observation {
                table: table.id.clone(),
                column: Some(column.clone()),
                kind: ObservationKind::ForeignKeyUnprofiled,
                reason: format!("{described} is not reported: {what} has no profile"),
            };
            let Some(foreign_table) = profile_of(&table.id) else {
                observations.push(unprofiled(format!("the table {}", qualified(&table.id))));
                continue;
            };
            let Some(key_table) = profile_of(referenced_table) else {
                observations.push(unprofiled(format!(
                    "the table {}",
                    qualified(referenced_table)
                )));
                continue;
            };
            let Some(foreign_column) = column_of(foreign_table, column) else {
                observations.push(unprofiled(format!(
                    "the column {}.{column}",
                    qualified(&table.id)
                )));
                continue;
            };
            let Some(key_column) = column_of(key_table, referenced_column) else {
                observations.push(unprofiled(format!(
                    "the column {}.{referenced_column}",
                    qualified(referenced_table)
                )));
                continue;
            };

            let pair = Pair {
                key_table,
                key_column,
                foreign_table,
                foreign_column,
                name_score: name_similarity(
                    &foreign_column.name,
                    &key_column.name,
                    key_table.table.name(),
                ),
            };
            let repeated = keys
                .iter()
                .any(|key| key.pair.from() == pair.from() && key.pair.to() == pair.to());
            if !repeated {
                keys.push(DeclaredKey {
                    pair,
                    name: name.clone(),
                });
            }
        }
    }
    keys
}

/// A foreign key for a message, such as
/// `the foreign key "fk_orders" (customer_id) -> main.customers (id)`.
fn describe_foreign_key(
    name: Option<&str>,
    columns: &[String],
    referenced_table: &TableId,
    referenced_columns: &[String],
) -> String {
    let named = name.map(|name| format!(" \"{name}\"")).unwrap_or_default();
    format!(
        "the foreign key{named} ({}) -> {} ({})",
        columns.join(", "),
        qualified(referenced_table),
        referenced_columns.join(", ")
    )
}

/// The candidate pairs in the order of the loops key table, key column, foreign
/// table, foreign column, pruned by kind, name similarity, and the two rules on
/// surrogate keys and non-id targets.
fn candidates(profiles: &[TableProfile]) -> Vec<Pair<'_>> {
    let mut candidates = Vec::new();
    for key_table in profiles {
        for key_column in &key_table.columns {
            if !is_key_candidate(key_column, key_table) {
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
                    if is_key_candidate(foreign_column, foreign_table)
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
                    candidates.push(Pair {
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

/// The value overlap of the column pair from `from` to `to`, measured as
/// discovery measures it: the share of the distinct non-null values of `from`
/// that are values of `to`, and 0 when `from` has no non-null value, with one
/// statement on `connection` with `options`, written in the connection's
/// dialect.
///
/// Each side reads the rows its profile in `profiles` describes: the whole
/// table, or the sample of a table over the row budget.
/// It is `None`, and no statement is sent, when the table or the column of
/// either endpoint has no profile in `profiles`.
/// Every error of the statement is returned unchanged.
pub fn measure_value_overlap(
    connection: &mut (impl Connection + ?Sized),
    profiles: &[TableProfile],
    from: &Endpoint,
    to: &Endpoint,
    options: &QueryOptions,
) -> Result<Option<f64>> {
    let profiled = |endpoint: &Endpoint| {
        let table = profiles
            .iter()
            .find(|profile| profile.table == endpoint.table)?;
        let column = table
            .columns
            .iter()
            .find(|column| column.name == endpoint.column)?;
        Some((table, column))
    };
    let (Some((foreign_table, foreign_column)), Some((key_table, key_column))) =
        (profiled(from), profiled(to))
    else {
        return Ok(None);
    };
    let pair = Pair {
        key_table,
        key_column,
        foreign_table,
        foreign_column,
        name_score: name_similarity(
            &foreign_column.name,
            &key_column.name,
            key_table.table.name(),
        ),
    };
    measure_overlap(connection, &pair, options).map(Some)
}

/// The share of the foreign column's distinct non-null values that are values of
/// the key column, and 0 when the foreign column has no non-null value.
///
/// Each side reads the rows its profile describes: the whole table, or the
/// sample of a table over the row budget.
fn measure_overlap(
    connection: &mut (impl Connection + ?Sized),
    pair: &Pair<'_>,
    options: &QueryOptions,
) -> Result<f64> {
    let statement = sql::overlap(
        connection.dialect(),
        pair.foreign_table.scope(),
        &pair.foreign_column.name,
        pair.key_table.scope(),
        &pair.key_column.name,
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
        let scope = |name: &str| {
            profiles
                .iter()
                .find(|profile| profile.table.name() == name)
                .map(TableProfile::scope)
                .unwrap()
        };
        sql::overlap(
            crate::SqlDialect::Generic,
            scope(foreign.0),
            foreign.1,
            scope(key.0),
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

    /// The observation time every test passes to discovery.
    fn observed_at() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_765_843_200_000)
    }

    /// The relationships discovered between `profiles` with no table metadata,
    /// so with no declared key: every one is inferred and stamped with
    /// [`observed_at`], and there is no observation.
    fn inferred(
        connection: &mut StubConnection,
        profiles: &[TableProfile],
        options: &QueryOptions,
    ) -> Result<Vec<Relationship>> {
        let discovery = discover_relationships(connection, [], profiles, options, observed_at())?;
        assert!(discovery.observations.is_empty(), "{discovery:?}");
        for relationship in &discovery.relationships {
            assert_eq!(relationship.kind, RelationshipKind::Inferred);
            assert_eq!(relationship.provenance, Provenance::Inference);
            assert_eq!(relationship.observed_at, observed_at());
        }
        Ok(discovery.relationships)
    }

    /// `metadata` with the single-column foreign key `column` referencing
    /// `referenced`.`referenced_column`, named `name`.
    fn with_foreign_key(
        mut metadata: TableMetadata,
        name: Option<&str>,
        columns: &[&str],
        referenced: &TableId,
        referenced_columns: &[&str],
    ) -> TableMetadata {
        metadata.constraints.push(Constraint::ForeignKey {
            name: name.map(str::to_string),
            columns: columns.iter().map(|column| (*column).to_string()).collect(),
            referenced_table: referenced.clone(),
            referenced_columns: referenced_columns
                .iter()
                .map(|column| (*column).to_string())
                .collect(),
        });
        metadata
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
    fn the_overlap_of_a_given_pair_is_measured_with_the_discovery_statement() {
        let profiles = vec![
            table("users", 4, vec![key("id", 4)]),
            table("payments", 8, vec![key("id", 8), reference("user_id")]),
        ];
        let mut connection = answering(
            &profiles,
            &[(("payments", "user_id"), ("users", "id"), (8, 2))],
        );
        let options = QueryOptions::default().max_rows(std::num::NonZeroUsize::MIN);

        let overlap = measure_value_overlap(
            &mut connection,
            &profiles,
            &endpoint("payments", "user_id"),
            &endpoint("users", "id"),
            &options,
        )
        .unwrap();

        assert_eq!(overlap, Some(0.25));
        assert_eq!(
            connection.executed(),
            [overlap_of(
                &profiles,
                ("payments", "user_id"),
                ("users", "id")
            )]
        );
        assert!(
            connection
                .options_seen()
                .iter()
                .all(|seen| *seen == options)
        );

        // An endpoint without a profiled table or column sends nothing.
        for (from, to) in [
            (endpoint("payments", "gone"), endpoint("users", "id")),
            (endpoint("payments", "user_id"), endpoint("missing", "id")),
        ] {
            let mut silent = StubConnection::new(Vec::new());
            let overlap =
                measure_value_overlap(&mut silent, &profiles, &from, &to, &options).unwrap();
            assert_eq!(overlap, None);
            assert!(silent.executed().is_empty());
        }
    }

    #[test]
    fn a_failed_overlap_statement_of_a_given_pair_is_returned_unchanged() {
        let profiles = vec![
            table("users", 4, vec![key("id", 4)]),
            table("payments", 8, vec![reference("user_id")]),
        ];
        let statement = overlap_of(&profiles, ("payments", "user_id"), ("users", "id"));
        for failure in Failure::ALL {
            let mut connection = answering(
                &profiles,
                &[(("payments", "user_id"), ("users", "id"), (8, 2))],
            )
            .failing(&statement, failure);
            let error = measure_value_overlap(
                &mut connection,
                &profiles,
                &endpoint("payments", "user_id"),
                &endpoint("users", "id"),
                &QueryOptions::default(),
            )
            .err()
            .unwrap();
            assert!(failure.produced(&error), "{failure:?}: {error:?}");
        }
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

        let relationships = inferred(&mut connection, &profiles, &options).unwrap();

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
        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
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
        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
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
        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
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
        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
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
        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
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
        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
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
        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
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
                let error = inferred(&mut connection, &profiles, &QueryOptions::default())
                    .err()
                    .unwrap();
                assert!(
                    failure.produced(&error),
                    "{failure:?} {statement}: {error:?}"
                );
            }
        }
    }

    /// The table metadata of `name` in `files`.`main`, with no column.
    fn bare(name: &str) -> TableMetadata {
        metadata(name, &[])
    }

    /// A declared foreign key is reported with its constraint and a confidence
    /// of 100 although its name similarity is 0 and its overlap is below the
    /// floor of inference, which would score it below the confidence floor;
    /// its signals are the evidence measured, and an inferred edge of the same
    /// source is reported beside it.
    #[test]
    fn a_declared_foreign_key_bypasses_the_floors_and_the_scoring() {
        let profiles = vec![
            table("customers", 5, vec![key("id", 5)]),
            table(
                "orders",
                20,
                vec![reference("buyer"), reference("customer_id")],
            ),
        ];
        let customers = bare("customers");
        let orders = with_foreign_key(
            bare("orders"),
            Some("fk_orders_buyer"),
            &["buyer"],
            &customers.id,
            &["id"],
        );
        let mut connection = answering(
            &profiles,
            &[
                (("orders", "buyer"), ("customers", "id"), (4, 1)),
                (("orders", "customer_id"), ("customers", "id"), (2, 2)),
            ],
        );

        let discovery = discover_relationships(
            &mut connection,
            [&customers, &orders],
            &profiles,
            &QueryOptions::default(),
            observed_at(),
        )
        .unwrap();

        assert!(discovery.observations.is_empty(), "{discovery:?}");
        assert_eq!(
            connection.executed(),
            [
                overlap_of(&profiles, ("orders", "buyer"), ("customers", "id")),
                overlap_of(&profiles, ("orders", "customer_id"), ("customers", "id")),
            ]
        );
        let relationships = &discovery.relationships;
        assert_eq!(
            keys(relationships),
            [
                "orders.buyer->customers.id",
                "orders.customer_id->customers.id"
            ]
        );

        let declared = &relationships[0];
        assert_eq!(declared.kind, RelationshipKind::Declared);
        assert_eq!(
            declared.provenance,
            Provenance::Constraint {
                name: Some("fk_orders_buyer".into())
            }
        );
        assert_eq!(declared.confidence, DECLARED_CONFIDENCE);
        assert_eq!(declared.cardinality, Cardinality::ManyToOne);
        assert_eq!(
            declared.signals,
            Signals {
                value_overlap: 0.25,
                name_similarity: 0.0,
                type_match: 1.0,
                cardinality_shape: 1.0,
            }
        );
        assert!(declared.signals.name_similarity < NAME_SIMILARITY_FLOOR);
        assert!(declared.signals.value_overlap < OVERLAP_FLOOR);
        // The weighted sum of the signals would be 34, below the floor.
        assert_eq!(confidence(&declared.signals), 34);
        assert!(confidence(&declared.signals) < CONFIDENCE_FLOOR);
        assert_eq!(declared.observed_at, observed_at());

        let inferred = &relationships[1];
        assert_eq!(inferred.kind, RelationshipKind::Inferred);
        assert_eq!(inferred.provenance, Provenance::Inference);
        assert_eq!(inferred.confidence, 100);
        assert_eq!(inferred.observed_at, observed_at());
    }

    /// A declared key that inference would also find is reported once, as
    /// declared, and its overlap is measured once; a one-to-one declared key
    /// also drops the inferred edge in the opposite direction, and a declared
    /// key still takes the place of its foreign column's best inferred target,
    /// so a weaker target does not take its place.
    #[test]
    fn a_declared_key_is_not_reported_again_as_inferred() {
        let profiles = vec![
            table("users", 3, vec![key("id", 3)]),
            table("payments", 4, vec![reference("user_id")]),
        ];
        let users = bare("users");
        let payments = with_foreign_key(bare("payments"), None, &["user_id"], &users.id, &["id"]);
        let mut connection = answering(
            &profiles,
            &[(("payments", "user_id"), ("users", "id"), (3, 3))],
        );
        let discovery = discover_relationships(
            &mut connection,
            [&users, &payments],
            &profiles,
            &QueryOptions::default(),
            observed_at(),
        )
        .unwrap();
        assert_eq!(connection.executed().len(), 1);
        assert_eq!(
            keys(&discovery.relationships),
            ["payments.user_id->users.id"]
        );
        assert_eq!(discovery.relationships[0].kind, RelationshipKind::Declared);
        assert_eq!(
            discovery.relationships[0].provenance,
            Provenance::Constraint { name: None }
        );

        // Without the constraint, inference finds the same key.
        let mut connection = answering(
            &profiles,
            &[(("payments", "user_id"), ("users", "id"), (3, 3))],
        );
        let found = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(keys(&found), ["payments.user_id->users.id"]);

        // Inference alone keeps the reverse direction of this one-to-one pair.
        let profiles = vec![
            table("customers", 5, vec![key("customer_id", 5)]),
            table("profiles", 5, vec![key("customer_id", 5)]),
        ];
        let forward = (("profiles", "customer_id"), ("customers", "customer_id"));
        let backward = (("customers", "customer_id"), ("profiles", "customer_id"));
        let overlaps = [
            (forward.0, forward.1, (5, 4)),
            (backward.0, backward.1, (5, 5)),
        ];
        let mut connection = answering(&profiles, &overlaps);
        let found = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();
        assert_eq!(
            keys(&found),
            ["customers.customer_id->profiles.customer_id"]
        );

        let customers = bare("customers");
        let profile_table = with_foreign_key(
            bare("profiles"),
            Some("fk_profile_customer"),
            &["customer_id"],
            &customers.id,
            &["customer_id"],
        );
        let mut connection = answering(&profiles, &overlaps);
        let discovery = discover_relationships(
            &mut connection,
            [&customers, &profile_table],
            &profiles,
            &QueryOptions::default(),
            observed_at(),
        )
        .unwrap();
        // The forward overlap is measured once, for the declared key.
        assert_eq!(
            connection.executed(),
            [
                overlap_of(&profiles, forward.0, forward.1),
                overlap_of(&profiles, backward.0, backward.1)
            ]
        );
        assert_eq!(
            keys(&discovery.relationships),
            ["profiles.customer_id->customers.customer_id"]
        );
        let declared = &discovery.relationships[0];
        assert_eq!(declared.kind, RelationshipKind::Declared);
        assert_eq!(declared.cardinality, Cardinality::OneToOne);
        assert_eq!(declared.signals.cardinality_shape, 0.8);
        assert_eq!(declared.signals.value_overlap, 0.8);
        assert_eq!(declared.confidence, DECLARED_CONFIDENCE);

        // `events.user_id` ties between `users.id` and `accounts.user_id`, and
        // inference keeps the first; declaring that one leaves no inferred
        // edge for the column.
        let profiles = vec![
            table("users", 10, vec![key("id", 10)]),
            table("accounts", 10, vec![key("user_id", 10)]),
            table("events", 50, vec![reference("user_id")]),
        ];
        let overlaps = [
            (("accounts", "user_id"), ("users", "id"), (10, 0)),
            (("events", "user_id"), ("users", "id"), (5, 5)),
            (("events", "user_id"), ("accounts", "user_id"), (5, 5)),
        ];
        let users = bare("users");
        let events = with_foreign_key(bare("events"), None, &["user_id"], &users.id, &["id"]);
        let mut connection = answering(&profiles, &overlaps);
        let discovery = discover_relationships(
            &mut connection,
            [&users, &events],
            &profiles,
            &QueryOptions::default(),
            observed_at(),
        )
        .unwrap();
        assert_eq!(connection.executed().len(), 3);
        assert_eq!(keys(&discovery.relationships), ["events.user_id->users.id"]);
        assert_eq!(discovery.relationships[0].kind, RelationshipKind::Declared);
    }

    /// A composite foreign key, a foreign key with an endpoint that has no
    /// profile and a bare table name two profiled tables share are each an
    /// observation naming them, and no statement is sent for them.
    #[test]
    fn foreign_keys_that_cannot_be_reported_are_observations() {
        let audit_users =
            crate::ident::SchemaId::new(crate::ident::SourceId::new("files"), "audit")
                .table("users");
        let mut profiles = vec![
            table("users", 3, vec![key("id", 3)]),
            table(
                "orders",
                4,
                vec![column("note", "VARCHAR", ColumnKind::Text, 0, 4)],
            ),
        ];
        profiles.push(TableProfile {
            table: audit_users.clone(),
            ..table("users", 0, Vec::new())
        });
        let users = bare("users");
        let secrets = bare("secrets");
        let orders = with_foreign_key(
            with_foreign_key(
                with_foreign_key(
                    with_foreign_key(
                        bare("orders"),
                        Some("fk_line"),
                        &["user_id", "line_no"],
                        &users.id,
                        &["id", "line_no"],
                    ),
                    None,
                    &["secret_id"],
                    &secrets.id,
                    &["id"],
                ),
                Some("fk_user"),
                &["user_id"],
                &users.id,
                &["id"],
            ),
            None,
            &["note"],
            &users.id,
            &["missing"],
        );
        let unread = with_foreign_key(bare("unread"), None, &["user_id"], &users.id, &["id"]);
        let mut connection = StubConnection::new(Vec::new());

        let discovery = discover_relationships(
            &mut connection,
            [&users, &orders, &unread],
            &profiles,
            &QueryOptions::default(),
            observed_at(),
        )
        .unwrap();

        assert!(discovery.relationships.is_empty(), "{discovery:?}");
        assert!(connection.executed().is_empty());
        let observation = |table: &TableId, column: Option<&str>, kind, reason: &str| Observation {
            table: table.clone(),
            column: column.map(str::to_string),
            kind,
            reason: reason.to_string(),
        };
        assert_eq!(
            discovery.observations,
            [
                observation(
                    &audit_users,
                    None,
                    ObservationKind::AmbiguousTableName,
                    "the tables main.users and audit.users share the bare name `users`, which \
                     relationship keys use, so their keys cannot tell them apart",
                ),
                observation(
                    &orders.id,
                    None,
                    ObservationKind::CompositeForeignKey,
                    "the foreign key \"fk_line\" (user_id, line_no) -> main.users (id, line_no) \
                     has more than one column; only a foreign key of one column is reported as \
                     a relationship",
                ),
                observation(
                    &orders.id,
                    Some("secret_id"),
                    ObservationKind::ForeignKeyUnprofiled,
                    "the foreign key (secret_id) -> main.secrets (id) is not reported: the table \
                     main.secrets has no profile",
                ),
                observation(
                    &orders.id,
                    Some("user_id"),
                    ObservationKind::ForeignKeyUnprofiled,
                    "the foreign key \"fk_user\" (user_id) -> main.users (id) is not reported: \
                     the column main.orders.user_id has no profile",
                ),
                observation(
                    &orders.id,
                    Some("note"),
                    ObservationKind::ForeignKeyUnprofiled,
                    "the foreign key (note) -> main.users (missing) is not reported: the column \
                     main.users.missing has no profile",
                ),
                observation(
                    &unread.id,
                    Some("user_id"),
                    ObservationKind::ForeignKeyUnprofiled,
                    "the foreign key (user_id) -> main.users (id) is not reported: the table \
                     main.unread has no profile",
                ),
            ]
        );
        for (kind, text) in [
            (
                ObservationKind::CompositeForeignKey,
                "composite-foreign-key",
            ),
            (
                ObservationKind::ForeignKeyUnprofiled,
                "foreign-key-unprofiled",
            ),
            (ObservationKind::AmbiguousTableName, "ambiguous-table-name"),
        ] {
            assert_eq!(kind.as_str(), text);
        }
    }

    /// Profiles of more than one source are refused before any statement, with
    /// an error that names Phase 8.
    #[test]
    fn cross_source_discovery_is_refused() {
        let warehouse =
            crate::ident::SchemaId::new(crate::ident::SourceId::new("warehouse"), "main")
                .table("payments");
        let mut profiles = vec![table("users", 3, vec![key("id", 3)])];
        profiles.push(TableProfile {
            table: warehouse,
            ..table("payments", 4, vec![reference("user_id")])
        });
        let mut connection = answering(
            &profiles,
            &[(("payments", "user_id"), ("users", "id"), (3, 3))],
        );

        let error = discover_relationships(
            &mut connection,
            [],
            &profiles,
            &QueryOptions::default(),
            observed_at(),
        )
        .err()
        .unwrap();

        match &error {
            Error::Routing { message } => {
                assert!(message.contains(CROSS_SOURCE_REFUSAL), "{message}");
                assert!(message.contains("`files`") && message.contains("`warehouse`"));
            }
            other => panic!("{other:?}"),
        }
        let text = error.to_string();
        assert!(
            text.contains("cross-source") && text.contains("Phase 8"),
            "{text}"
        );
        assert!(connection.executed().is_empty());

        // The metadata of a table of another source is refused as well.
        let other = TableMetadata {
            id: TableId::new(
                crate::ident::SchemaId::new(crate::ident::SourceId::new("warehouse"), "main"),
                "orders",
            ),
            ..bare("orders")
        };
        let error = discover_relationships(
            &mut connection,
            [&other],
            &profiles[..1],
            &QueryOptions::default(),
            observed_at(),
        )
        .err()
        .unwrap();
        assert!(matches!(error, Error::Routing { .. }), "{error:?}");
    }

    /// A sampled table's uniqueness compares the distinct count with the sample
    /// size, and every overlap statement reads the sample of each side that is
    /// over the budget.
    #[test]
    fn sampled_tables_are_related_on_their_samples() {
        let sampled = |profile: TableProfile, rows: u64| TableProfile {
            row_count: 5_000,
            row_count_exactness: Exactness::Estimated,
            sample_size: Some(rows),
            sampling: Some(sql::Sampling::Limit { rows }),
            ..profile
        };
        let mut users = table("users", 5_000, vec![key("id", 1_000)]);
        users.columns[0].exactness = ColumnExactness::all(Exactness::Sampled);
        let profiles = vec![
            sampled(users, 1_000),
            sampled(table("events", 5_000, vec![reference("user_id")]), 1_000),
            table("logins", 4, vec![reference("user_id")]),
        ];
        let mut connection = answering(
            &profiles,
            &[
                (("events", "user_id"), ("users", "id"), (2, 2)),
                (("logins", "user_id"), ("users", "id"), (2, 2)),
            ],
        );

        let relationships = inferred(&mut connection, &profiles, &QueryOptions::default()).unwrap();

        assert_eq!(
            keys(&relationships),
            ["events.user_id->users.id", "logins.user_id->users.id"]
        );
        let executed = connection.executed();
        assert_eq!(executed.len(), 2);
        for statement in &executed {
            assert!(
                statement.contains("FROM (SELECT * FROM \"main\".\"users\" LIMIT 1000) AS sampled"),
                "{statement}"
            );
            assert!(
                !statement.contains("FROM \"main\".\"users\") k"),
                "{statement}"
            );
            assert!(!statement.contains("\"main\".\"events\" f"), "{statement}");
        }
        assert!(executed[0].contains("FROM (SELECT * FROM \"main\".\"events\" LIMIT 1000) f"));
        assert!(executed[1].contains("FROM \"main\".\"logins\" f"));
    }
}
