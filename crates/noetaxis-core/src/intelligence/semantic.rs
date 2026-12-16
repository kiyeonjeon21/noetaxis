//! The semantic model: business entities rolled up from tables, their profiles
//! and their relationships.
//!
//! A port of the TypeScript implementation's
//! `src/core/discovery/semantic-model.ts` without its YAML rendering and without
//! a generation time.
//! Tables are named by their bare name, as [`TableId::name`](crate::TableId::name)
//! gives it, exactly as the oracle names them.

use std::collections::{HashMap, HashSet};

use super::kind::ColumnKind;
use super::profile::{ColumnProfile, TableProfile};
use super::relationships::{Cardinality, Relationship};
use super::signals::{is_id_like, singularize, split_tokens};

/// A text or other column is categorical only when its distinct count is at most
/// this.
const CATEGORICAL_MAX_DISTINCT: u64 = 50;
/// A categorical dimension lists its values only when its distinct count is at
/// most this.
const CATEGORICAL_VALUES_MAX: u64 = 25;
/// A categorical column has at most this share of its table's row count as
/// distinct values.
const CATEGORICAL_MAX_DISTINCT_RATIO: f64 = 0.5;

/// The semantic model: one entity per table, in the order of the table names.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SemanticModel {
    /// The entities.
    pub entities: Vec<SemanticEntity>,
}

/// A named business entity derived from a table and its relationships.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticEntity {
    /// The PascalCase singular name, such as `User`; see [`entity_name`].
    pub name: String,
    /// The bare name of the source table, such as `users`.
    pub table: String,
    /// A description, set only by a glossary.
    pub description: Option<String>,
    /// Alternative surface terms: the table name, its singular and its spaced
    /// form, then glossary synonyms.
    pub synonyms: Vec<String>,
    /// The groupable and filterable attributes derived from the table's columns.
    pub dimensions: Vec<SemanticDimension>,
    /// The aggregations available over the entity.
    pub measures: Vec<SemanticMeasure>,
    /// The names of the entities this entity references.
    pub belongs_to: Vec<String>,
    /// The names of the entities that reference this one many-to-one.
    pub has_many: Vec<String>,
    /// The names of the entities that reference this one one-to-one.
    pub has_one: Vec<String>,
}

/// The kind of a dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DimensionKind {
    /// A small set of discrete values.
    Categorical,
    /// A date or time.
    Time,
}

impl DimensionKind {
    /// `categorical` or `time`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Categorical => "categorical",
            Self::Time => "time",
        }
    }
}

/// The natural rollup grain of a time dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeGrain {
    /// One value per day.
    Day,
}

impl TimeGrain {
    /// `day`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
        }
    }
}

/// A groupable and filterable attribute of an entity, derived from a column.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticDimension {
    /// The dimension name, the column name.
    pub name: String,
    /// The column.
    pub column: String,
    /// The kind.
    pub kind: DimensionKind,
    /// The rollup grain of a time dimension, and `None` for a categorical one.
    pub grain: Option<TimeGrain>,
    /// The values of a boolean column, or of a categorical column with at most
    /// 25 distinct values and at least one top value.
    pub values: Option<Vec<String>>,
    /// A description, set only by a glossary.
    pub description: Option<String>,
    /// Alternative surface terms, set only by a glossary.
    pub synonyms: Option<Vec<String>>,
}

/// The aggregation of a measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Aggregation {
    /// The number of rows.
    Count,
    /// The sum of a column.
    Sum,
}

impl Aggregation {
    /// `count` or `sum`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
        }
    }
}

/// A named aggregation over an entity.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticMeasure {
    /// The measure name: `<table>_count` or `sum_<column>`, prefixed with
    /// `<table>_` when another table has a measure of the same name.
    pub name: String,
    /// The aggregation.
    pub agg: Aggregation,
    /// The summed column, and `None` for a count.
    pub column: Option<String>,
    /// The table the measure is counted once per row of: summing it after a join
    /// that repeats those rows double-counts.
    pub grain: String,
    /// A description, set only by a glossary.
    pub description: Option<String>,
    /// Alternative surface terms, set only by a glossary.
    pub synonyms: Option<Vec<String>>,
}

/// `token` with its first character in upper case.
fn capitalize(token: &str) -> String {
    let mut characters = token.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// The tokens of `value` capitalized and joined, or `value` itself when it has
/// no token.
fn pascal_case(value: &str) -> String {
    let joined: String = split_tokens(value)
        .iter()
        .map(|token| capitalize(token))
        .collect();
    if joined.is_empty() {
        value.to_string()
    } else {
        joined
    }
}

/// The PascalCase singular entity name of `table`, such as `OrderItem` for
/// `order_items`.
pub fn entity_name(table: &str) -> String {
    let singular = pascal_case(&singularize(table));
    if !singular.is_empty() {
        return singular;
    }
    let full = pascal_case(table);
    if !full.is_empty() {
        return full;
    }
    table.to_string()
}

/// Appends `value` to `list` unless it is already there.
fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|existing| existing == value) {
        list.push(value.to_string());
    }
}

/// One entity name per table: [`entity_name`], and on a collision the
/// PascalCase of the full table name, then that name with a suffix from 2.
///
/// A table named twice gets the name of its last occurrence.
fn name_entities(table_names: &[String]) -> HashMap<String, String> {
    let mut by_table = HashMap::new();
    let mut used = HashSet::new();
    for table in table_names {
        let mut name = entity_name(table);
        if used.contains(&name) {
            let full = pascal_case(table);
            let base = if full.is_empty() { name } else { full };
            name = base.clone();
            let mut suffix: u64 = 2;
            while used.contains(&name) {
                name = format!("{base}{suffix}");
                suffix += 1;
            }
        }
        used.insert(name.clone());
        by_table.insert(table.clone(), name);
    }
    by_table
}

/// The table name, its singular and its spaced form, without blanks, the entity
/// name or duplicates.
fn derive_synonyms(table: &str, entity_name: &str) -> Vec<String> {
    let spaced = split_tokens(table).join(" ");
    let mut synonyms: Vec<String> = Vec::new();
    for term in [table.to_string(), singularize(table), spaced] {
        if !term.is_empty() && term != entity_name && !synonyms.contains(&term) {
            synonyms.push(term);
        }
    }
    synonyms
}

/// The columns of `table` that are an endpoint of a relationship.
fn key_columns<'a>(table: &str, relationships: &'a [Relationship]) -> HashSet<&'a str> {
    let mut keys = HashSet::new();
    for relationship in relationships {
        if relationship.from.table.name() == table {
            keys.insert(relationship.from.column.as_str());
        }
        if relationship.to.table.name() == table {
            keys.insert(relationship.to.column.as_str());
        }
    }
    keys
}

/// The dimension a non-key, non-numeric column gives, if any.
fn dimension_for(column: &ColumnProfile, row_count: u64) -> Option<SemanticDimension> {
    let dimension = |kind, grain, values| SemanticDimension {
        name: column.name.clone(),
        column: column.name.clone(),
        kind,
        grain,
        values,
        description: None,
        synonyms: None,
    };
    let top_values = || -> Vec<String> {
        column
            .top_values
            .iter()
            .map(|top| top.value.clone())
            .collect()
    };
    match column.kind {
        ColumnKind::Date => Some(dimension(DimensionKind::Time, Some(TimeGrain::Day), None)),
        ColumnKind::Boolean => Some(dimension(
            DimensionKind::Categorical,
            None,
            Some(top_values()),
        )),
        ColumnKind::Text | ColumnKind::Other => {
            let distinct = column.distinct_count;
            let categorical = distinct <= CATEGORICAL_MAX_DISTINCT
                && (row_count == 0
                    || distinct as f64 <= row_count as f64 * CATEGORICAL_MAX_DISTINCT_RATIO);
            categorical.then(|| {
                let values = (distinct <= CATEGORICAL_VALUES_MAX && !column.top_values.is_empty())
                    .then(top_values);
                dimension(DimensionKind::Categorical, None, values)
            })
        }
        ColumnKind::Numeric => None,
    }
}

/// The dimensions and measures of `table` from its profile: the row count
/// first, a sum per numeric column and a dimension per other column, skipping
/// relationship endpoints and id-like columns.
fn enrich_entity(
    table: &str,
    profile: &TableProfile,
    relationships: &[Relationship],
) -> (Vec<SemanticDimension>, Vec<SemanticMeasure>) {
    let keys = key_columns(table, relationships);
    let mut dimensions = Vec::new();
    let mut measures = vec![SemanticMeasure {
        name: format!("{table}_count"),
        agg: Aggregation::Count,
        column: None,
        grain: table.to_string(),
        description: None,
        synonyms: None,
    }];

    for column in &profile.columns {
        if keys.contains(column.name.as_str()) || is_id_like(&column.name, table) {
            continue;
        }
        if column.kind == ColumnKind::Numeric {
            measures.push(SemanticMeasure {
                name: format!("sum_{}", column.name),
                agg: Aggregation::Sum,
                column: Some(column.name.clone()),
                grain: table.to_string(),
                description: None,
                synonyms: None,
            });
            continue;
        }
        if let Some(dimension) = dimension_for(column, profile.row_count) {
            dimensions.push(dimension);
        }
    }

    (dimensions, measures)
}

/// Makes measure names unique across the model: every holder of a name that
/// more than one measure has is renamed to `<table>_<name>`, so the outcome never
/// depends on table order.
fn disambiguate_measures(entities: &mut [SemanticEntity]) {
    let mut owners: Vec<(String, Vec<usize>)> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for (index, entity) in entities.iter().enumerate() {
        for measure in &entity.measures {
            match positions
                .get(&measure.name)
                .and_then(|&position| owners.get_mut(position))
            {
                Some((_, holders)) => holders.push(index),
                None => {
                    positions.insert(measure.name.clone(), owners.len());
                    owners.push((measure.name.clone(), vec![index]));
                }
            }
        }
    }

    for (name, holders) in owners {
        if holders.len() < 2 {
            continue;
        }
        for index in holders {
            let Some(entity) = entities.get_mut(index) else {
                continue;
            };
            let table = &entity.table;
            if let Some(measure) = entity
                .measures
                .iter_mut()
                .find(|measure| measure.name == name)
            {
                measure.name = format!("{table}_{name}");
            }
        }
    }
}

/// Rolls `table_names` into entities, with dimensions and measures from
/// `profiles` and associations from `relationships`.
///
/// Every table gets one entity, in the given order, named by [`entity_name`]
/// with collisions resolved deterministically.
/// A table without a profile, or every table when `profiles` is `None`, gets no
/// dimension and no measure.
/// A relationship from table A to table B makes A belong to B, and B have many
/// A, or have one A for a one-to-one relationship, in relationship order without
/// duplicates; a relationship that names a table not in `table_names` is
/// skipped.
pub fn build_semantic_model<I, S>(
    table_names: I,
    relationships: &[Relationship],
    profiles: Option<&[TableProfile]>,
) -> SemanticModel
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let table_names: Vec<String> = table_names
        .into_iter()
        .map(|name| name.as_ref().to_string())
        .collect();
    let names = name_entities(&table_names);
    let mut profile_by_table: HashMap<&str, &TableProfile> = HashMap::new();
    for profile in profiles.unwrap_or_default() {
        profile_by_table.insert(profile.table.name(), profile);
    }

    let mut entities: Vec<SemanticEntity> = table_names
        .iter()
        .map(|table| {
            // Every table was named by `name_entities`.
            let name = names
                .get(table)
                .cloned()
                .unwrap_or_else(|| entity_name(table));
            let (dimensions, measures) = match profile_by_table.get(table.as_str()) {
                Some(profile) => enrich_entity(table, profile, relationships),
                None => (Vec::new(), Vec::new()),
            };
            SemanticEntity {
                synonyms: derive_synonyms(table, &name),
                name,
                table: table.clone(),
                description: None,
                dimensions,
                measures,
                belongs_to: Vec::new(),
                has_many: Vec::new(),
                has_one: Vec::new(),
            }
        })
        .collect();
    disambiguate_measures(&mut entities);

    let mut by_table: HashMap<String, usize> = HashMap::new();
    for (index, entity) in entities.iter().enumerate() {
        by_table.insert(entity.table.clone(), index);
    }
    for relationship in relationships {
        let (Some(&from), Some(&to)) = (
            by_table.get(relationship.from.table.name()),
            by_table.get(relationship.to.table.name()),
        ) else {
            continue;
        };
        let (Some(from_name), Some(to_name)) = (
            entities.get(from).map(|entity| entity.name.clone()),
            entities.get(to).map(|entity| entity.name.clone()),
        ) else {
            continue;
        };
        if let Some(entity) = entities.get_mut(from) {
            push_unique(&mut entity.belongs_to, &to_name);
        }
        if let Some(entity) = entities.get_mut(to) {
            match relationship.cardinality {
                Cardinality::OneToOne => push_unique(&mut entity.has_one, &from_name),
                Cardinality::ManyToOne => push_unique(&mut entity.has_many, &from_name),
            }
        }
    }

    SemanticModel { entities }
}

#[cfg(test)]
mod tests {
    use super::super::profile::{ColumnExactness, Exactness, TopValue};
    use super::super::signals::Signals;
    use super::super::stub::metadata;
    use super::*;
    use crate::intelligence::{Endpoint, Provenance, RelationshipKind};

    fn relationship(
        from: (&str, &str),
        to: (&str, &str),
        cardinality: Cardinality,
    ) -> Relationship {
        Relationship {
            from: Endpoint {
                table: metadata(from.0, &[]).id,
                column: from.1.into(),
            },
            to: Endpoint {
                table: metadata(to.0, &[]).id,
                column: to.1.into(),
            },
            confidence: 100,
            cardinality,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 1.0,
                type_match: 1.0,
                cardinality_shape: 1.0,
            },
            kind: RelationshipKind::Inferred,
            provenance: Provenance::Inference,
            observed_at: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    fn many(from: (&str, &str), to: (&str, &str)) -> Relationship {
        relationship(from, to, Cardinality::ManyToOne)
    }

    /// A column profile of `kind` with `distinct` distinct values and the given
    /// top values.
    fn column(name: &str, kind: ColumnKind, distinct: u64, top: &[(&str, u64)]) -> ColumnProfile {
        ColumnProfile {
            name: name.into(),
            declared_type: None,
            kind,
            null_count: 0,
            null_percent: 0.0,
            distinct_count: distinct,
            min: None,
            max: None,
            avg: None,
            top_values: top
                .iter()
                .map(|(value, count)| TopValue {
                    value: (*value).into(),
                    count: *count,
                })
                .collect(),
            exactness: ColumnExactness::all(Exactness::Exact),
        }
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

    /// `id` is a unique key, `plan` low-cardinality text, `created_at` a date,
    /// and `age` unique and non-null but not a key, so it is still a measure.
    fn users_profile() -> TableProfile {
        table(
            "users",
            10,
            vec![
                column("id", ColumnKind::Numeric, 10, &[]),
                column("plan", ColumnKind::Text, 2, &[("free", 6), ("paid", 4)]),
                column("created_at", ColumnKind::Date, 9, &[]),
                column("age", ColumnKind::Numeric, 10, &[]),
            ],
        )
    }

    /// `user_id` is a relationship endpoint, so it is no measure.
    fn payments_profile() -> TableProfile {
        table(
            "payments",
            20,
            vec![
                column("id", ColumnKind::Numeric, 20, &[]),
                column("user_id", ColumnKind::Numeric, 10, &[]),
                column("amount", ColumnKind::Numeric, 18, &[]),
            ],
        )
    }

    fn entity<'a>(model: &'a SemanticModel, name: &str) -> &'a SemanticEntity {
        model
            .entities
            .iter()
            .find(|entity| entity.name == name)
            .unwrap()
    }

    fn measure_names(entity: &SemanticEntity) -> Vec<&str> {
        entity
            .measures
            .iter()
            .map(|measure| measure.name.as_str())
            .collect()
    }

    fn sorted(list: &[String]) -> Vec<String> {
        let mut list = list.to_vec();
        list.sort();
        list
    }

    /// Oracle: "entityName singularizes and PascalCases".
    #[test]
    fn entity_name_singularizes_and_pascal_cases() {
        assert_eq!(entity_name("users"), "User");
        assert_eq!(entity_name("payments"), "Payment");
        assert_eq!(entity_name("order_items"), "OrderItem");
        assert_eq!(entity_name("companies"), "Company");
        assert_eq!(entity_name("__"), "__");
    }

    /// Oracle: "buildSemanticModel derives associations from relationships".
    #[test]
    fn build_semantic_model_derives_associations_from_relationships() {
        let model = build_semantic_model(
            ["users", "payments", "events"],
            &[
                many(("payments", "user_id"), ("users", "id")),
                many(("events", "user_id"), ("users", "id")),
            ],
            None,
        );
        let mut names: Vec<&str> = model.entities.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Event", "Payment", "User"]);
        assert_eq!(
            sorted(&entity(&model, "User").has_many),
            ["Event", "Payment"]
        );
        assert_eq!(entity(&model, "Payment").belongs_to, ["User"]);
        assert_eq!(entity(&model, "Event").belongs_to, ["User"]);
        assert!(entity(&model, "User").belongs_to.is_empty());
        // Associations keep relationship order.
        assert_eq!(entity(&model, "User").has_many, ["Payment", "Event"]);
    }

    /// Oracle: "buildSemanticModel uses has_one for one-to-one".
    #[test]
    fn build_semantic_model_uses_has_one_for_one_to_one() {
        let model = build_semantic_model(
            ["users", "profiles"],
            &[relationship(
                ("profiles", "user_id"),
                ("users", "id"),
                Cardinality::OneToOne,
            )],
            None,
        );
        let user = entity(&model, "User");
        assert_eq!(user.has_one, ["Profile"]);
        assert!(user.has_many.is_empty());
    }

    /// Oracle: "entity name collisions are de-duplicated".
    #[test]
    fn entity_name_collisions_are_de_duplicated() {
        let model = build_semantic_model(["users", "user"], &[], None);
        let names: Vec<&str> = model.entities.iter().map(|e| e.name.as_str()).collect();
        // `user` falls back to the PascalCase of its full name, then a suffix.
        assert_eq!(names, ["User", "User2"]);

        let model = build_semantic_model(["users", "user_s", "users_"], &[], None);
        let names: Vec<&str> = model.entities.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["User", "UserS", "Users"]);
    }

    /// Oracle: "buildSemanticModel derives dimensions and measures from profiles".
    #[test]
    fn build_semantic_model_derives_dimensions_and_measures_from_profiles() {
        let profiles = [users_profile(), payments_profile()];
        let model = build_semantic_model(
            ["users", "payments"],
            &[many(("payments", "user_id"), ("users", "id"))],
            Some(&profiles),
        );
        let user = entity(&model, "User");

        let plan = user.dimensions.iter().find(|d| d.name == "plan").unwrap();
        assert_eq!(
            *plan,
            SemanticDimension {
                name: "plan".into(),
                column: "plan".into(),
                kind: DimensionKind::Categorical,
                grain: None,
                values: Some(vec!["free".into(), "paid".into()]),
                description: None,
                synonyms: None,
            }
        );
        assert!(user.dimensions.iter().any(|d| d.name == "created_at"
            && d.kind == DimensionKind::Time
            && d.grain == Some(TimeGrain::Day)));
        assert!(!user.dimensions.iter().any(|d| d.column == "id"));

        assert!(
            user.measures
                .iter()
                .any(|m| m.name == "users_count" && m.agg == Aggregation::Count)
        );
        assert!(user.measures.iter().any(|m| m.name == "sum_age"
            && m.agg == Aggregation::Sum
            && m.column.as_deref() == Some("age")));

        let payment = entity(&model, "Payment");
        assert!(
            !payment
                .measures
                .iter()
                .any(|m| m.column.as_deref() == Some("id"))
        );
        assert!(
            !payment
                .measures
                .iter()
                .any(|m| m.column.as_deref() == Some("user_id"))
        );
        assert!(payment.measures.iter().any(|m| m.name == "sum_amount"));
        // The row count comes first.
        assert_eq!(measure_names(payment), ["payments_count", "sum_amount"]);
    }

    /// Oracle: "buildSemanticModel derives synonyms from the table name".
    #[test]
    fn build_semantic_model_derives_synonyms_from_the_table_name() {
        let model = build_semantic_model(["order_items"], &[], None);
        let entity = &model.entities[0];
        assert_eq!(entity.name, "OrderItem");
        assert_eq!(
            entity.synonyms,
            ["order_items", "order_item", "order items"]
        );

        // A singular table has no distinct singular form.
        let model = build_semantic_model(["user"], &[], None);
        assert_eq!(model.entities[0].synonyms, ["user"]);
    }

    /// Oracle: "buildSemanticModel without profiles leaves dimensions/measures
    /// empty".
    #[test]
    fn build_semantic_model_without_profiles_leaves_dimensions_and_measures_empty() {
        let model = build_semantic_model(
            ["users", "payments"],
            &[many(("payments", "user_id"), ("users", "id"))],
            None,
        );
        let user = entity(&model, "User");
        assert!(user.dimensions.is_empty());
        assert!(user.measures.is_empty());
    }

    #[test]
    fn a_table_without_a_profile_gets_no_dimension_or_measure() {
        let profiles = [users_profile()];
        let model = build_semantic_model(["users", "payments"], &[], Some(&profiles));
        assert_eq!(
            measure_names(entity(&model, "User")),
            ["users_count", "sum_age"]
        );
        let payment = entity(&model, "Payment");
        assert!(payment.dimensions.is_empty());
        assert!(payment.measures.is_empty());
    }

    /// Oracle: the grain half of "measures carry the grain they are valid at, and
    /// the context warns about it".
    #[test]
    fn measures_carry_the_grain_they_are_valid_at() {
        let profiles = [
            table(
                "orders",
                3,
                vec![
                    column("id", ColumnKind::Numeric, 3, &[]),
                    column("total", ColumnKind::Numeric, 3, &[]),
                ],
            ),
            table(
                "order_lines",
                5,
                vec![
                    column("id", ColumnKind::Numeric, 5, &[]),
                    column("order_id", ColumnKind::Numeric, 3, &[]),
                    column("qty", ColumnKind::Numeric, 4, &[]),
                ],
            ),
        ];
        let model = build_semantic_model(
            ["orders", "order_lines"],
            &[many(("order_lines", "order_id"), ("orders", "id"))],
            Some(&profiles),
        );
        let orders = &model.entities[0];
        let total = orders
            .measures
            .iter()
            .find(|m| m.column.as_deref() == Some("total"))
            .unwrap();
        assert_eq!(total.grain, "orders");
        let count = orders
            .measures
            .iter()
            .find(|m| m.agg == Aggregation::Count)
            .unwrap();
        assert_eq!(count.grain, "orders");
        assert_eq!(orders.has_many, ["OrderLine"]);

        let lines = &model.entities[1];
        assert!(lines.has_many.is_empty());
        assert!(lines.measures.iter().all(|m| m.grain == "order_lines"));
    }

    #[test]
    fn dimension_thresholds_follow_the_oracle() {
        let top = [("a", 1)];
        let profiles = [table(
            "t",
            100,
            vec![
                // At most 25 distinct values: listed.
                column("small", ColumnKind::Text, 25, &top),
                // 26 to 50: categorical, values not listed.
                column("medium", ColumnKind::Text, 26, &top),
                column("fifty", ColumnKind::Other, 50, &top),
                // Above 50: not a dimension.
                column("large", ColumnKind::Text, 51, &top),
                // No top values: categorical without values.
                column("bare", ColumnKind::Text, 3, &[]),
                // A boolean always lists its top values, even none.
                column("flag", ColumnKind::Boolean, 0, &[]),
            ],
        )];
        let model = build_semantic_model(["t"], &[], Some(&profiles));
        let dimensions: Vec<(&str, Option<usize>)> = model.entities[0]
            .dimensions
            .iter()
            .map(|d| (d.name.as_str(), d.values.as_ref().map(Vec::len)))
            .collect();
        assert_eq!(
            dimensions,
            [
                ("small", Some(1)),
                ("medium", None),
                ("fifty", None),
                ("bare", None),
                ("flag", Some(0)),
            ]
        );

        // The distinct count may be at most half the row count, and any count
        // for an empty table.
        let profiles = [
            table("half", 10, vec![column("c", ColumnKind::Text, 5, &top)]),
            table("over", 9, vec![column("c", ColumnKind::Text, 5, &top)]),
            table("empty", 0, vec![column("c", ColumnKind::Text, 5, &top)]),
        ];
        let model = build_semantic_model(["half", "over", "empty"], &[], Some(&profiles));
        let counts: Vec<usize> = model.entities.iter().map(|e| e.dimensions.len()).collect();
        assert_eq!(counts, [1, 0, 1]);
    }

    #[test]
    fn id_like_columns_are_skipped() {
        let profiles = [table(
            "accounts",
            10,
            vec![
                column("account_id", ColumnKind::Numeric, 10, &[]),
                column("Owner_ID", ColumnKind::Text, 2, &[("x", 1)]),
                column("balance", ColumnKind::Numeric, 10, &[]),
            ],
        )];
        let model = build_semantic_model(["accounts"], &[], Some(&profiles));
        let accounts = &model.entities[0];
        assert!(accounts.dimensions.is_empty());
        assert_eq!(measure_names(accounts), ["accounts_count", "sum_balance"]);
    }

    #[test]
    fn colliding_measure_names_are_qualified_independent_of_table_order() {
        let invoices = table(
            "invoices",
            10,
            vec![
                column("amount", ColumnKind::Numeric, 10, &[]),
                column("tax", ColumnKind::Numeric, 10, &[]),
            ],
        );
        let refunds = table(
            "refunds",
            10,
            vec![column("amount", ColumnKind::Numeric, 10, &[])],
        );
        let forward = [invoices.clone(), refunds.clone()];
        let backward = [refunds, invoices];
        let one = build_semantic_model(["invoices", "refunds"], &[], Some(&forward));
        let other = build_semantic_model(["refunds", "invoices"], &[], Some(&backward));
        for model in [&one, &other] {
            assert_eq!(
                measure_names(entity(model, "Invoice")),
                ["invoices_count", "invoices_sum_amount", "sum_tax"]
            );
            assert_eq!(
                measure_names(entity(model, "Refund")),
                ["refunds_count", "refunds_sum_amount"]
            );
        }
    }

    #[test]
    fn associations_are_unique_and_skip_unknown_tables() {
        let model = build_semantic_model(
            ["users", "payments"],
            &[
                many(("payments", "user_id"), ("users", "id")),
                many(("payments", "payer_id"), ("users", "id")),
                many(("refunds", "user_id"), ("users", "id")),
            ],
            None,
        );
        assert_eq!(entity(&model, "User").has_many, ["Payment"]);
        assert_eq!(entity(&model, "Payment").belongs_to, ["User"]);
    }
}
