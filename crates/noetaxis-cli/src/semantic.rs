//! The JSON output of `noetaxis model` and `noetaxis resolve`.
//!
//! Each command writes one JSON document, followed by one newline:
//!
//! ```text
//! model:   {"entities":[{"name":..,"table":..,"description":..,"synonyms":[..],"dimensions":[{"name":..,"column":..,"kind":..,"grain":..,"values":[..],"description":..,"synonyms":[..]}],"measures":[{"name":..,"agg":..,"column":..,"grain":..,"description":..,"synonyms":[..]}],"belongsTo":[..],"hasMany":[..],"hasOne":[..]}]}
//! resolve: {"matches":[{"term":..,"kind":..,"target":{"entity":..,"table":..,"column":..,"metric":..},"resolvesTo":..,"score":..}]}
//! ```
//!
//! Keys appear in exactly that order, because every object is a struct whose
//! fields serde writes in declaration order.
//! An optional key is written only when it is set: the description of an
//! entity, the grain, values, description and synonyms of a dimension, the
//! column, description and synonyms of a measure, and the column and metric of
//! a target.
//! Table names are bare, without their schema, and the model has no generation
//! time, so the same sources always print the same bytes.

use std::io::{self, Write};

use noetaxis_core::intelligence::{
    ResolvedTerm, SemanticDimension, SemanticEntity, SemanticMeasure, SemanticModel, TermTarget,
    format_target,
};
use serde::Serialize;

use crate::intelligence::write_document;

/// Writes the model document of `model` to `out`, followed by a newline.
pub fn write_model(out: &mut impl Write, model: &SemanticModel) -> io::Result<()> {
    let document = ModelDocument {
        entities: model.entities.iter().map(EntityJson::from).collect(),
    };
    write_document(out, &document)
}

/// Writes the resolve document of `matches` to `out`, followed by a newline.
pub fn write_matches(out: &mut impl Write, matches: &[ResolvedTerm<'_>]) -> io::Result<()> {
    let document = ResolveDocument {
        matches: matches.iter().map(MatchJson::from).collect(),
    };
    write_document(out, &document)
}

#[derive(Serialize)]
struct ModelDocument<'a> {
    entities: Vec<EntityJson<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EntityJson<'a> {
    name: &'a str,
    table: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    synonyms: &'a [String],
    dimensions: Vec<DimensionJson<'a>>,
    measures: Vec<MeasureJson<'a>>,
    belongs_to: &'a [String],
    has_many: &'a [String],
    has_one: &'a [String],
}

impl<'a> From<&'a SemanticEntity> for EntityJson<'a> {
    fn from(entity: &'a SemanticEntity) -> Self {
        Self {
            name: &entity.name,
            table: &entity.table,
            description: entity.description.as_deref(),
            synonyms: &entity.synonyms,
            dimensions: entity.dimensions.iter().map(DimensionJson::from).collect(),
            measures: entity.measures.iter().map(MeasureJson::from).collect(),
            belongs_to: &entity.belongs_to,
            has_many: &entity.has_many,
            has_one: &entity.has_one,
        }
    }
}

#[derive(Serialize)]
struct DimensionJson<'a> {
    name: &'a str,
    column: &'a str,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    grain: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    values: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    synonyms: Option<&'a [String]>,
}

impl<'a> From<&'a SemanticDimension> for DimensionJson<'a> {
    fn from(dimension: &'a SemanticDimension) -> Self {
        Self {
            name: &dimension.name,
            column: &dimension.column,
            kind: dimension.kind.as_str(),
            grain: dimension.grain.map(|grain| grain.as_str()),
            values: dimension.values.as_deref(),
            description: dimension.description.as_deref(),
            synonyms: dimension.synonyms.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct MeasureJson<'a> {
    name: &'a str,
    agg: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<&'a str>,
    grain: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    synonyms: Option<&'a [String]>,
}

impl<'a> From<&'a SemanticMeasure> for MeasureJson<'a> {
    fn from(measure: &'a SemanticMeasure) -> Self {
        Self {
            name: &measure.name,
            agg: measure.agg.as_str(),
            column: measure.column.as_deref(),
            grain: &measure.grain,
            description: measure.description.as_deref(),
            synonyms: measure.synonyms.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct ResolveDocument<'a> {
    matches: Vec<MatchJson<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MatchJson<'a> {
    term: &'a str,
    kind: &'static str,
    target: TargetJson<'a>,
    resolves_to: String,
    score: f64,
}

impl<'a> From<&ResolvedTerm<'a>> for MatchJson<'a> {
    fn from(resolved: &ResolvedTerm<'a>) -> Self {
        let entry = resolved.entry;
        Self {
            term: &entry.term,
            kind: entry.kind.as_str(),
            target: TargetJson::from(&entry.target),
            resolves_to: format_target(&entry.target),
            score: resolved.score,
        }
    }
}

#[derive(Serialize)]
struct TargetJson<'a> {
    entity: &'a str,
    table: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metric: Option<&'a str>,
}

impl<'a> From<&'a TermTarget> for TargetJson<'a> {
    fn from(target: &'a TermTarget) -> Self {
        Self {
            entity: &target.entity,
            table: &target.table,
            column: target.column.as_deref(),
            metric: target.metric.as_deref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noetaxis_core::intelligence::{Aggregation, DimensionKind, TermEntry, TermKind, TimeGrain};

    fn render(write: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> String {
        let mut out = Vec::new();
        write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn model_keys_are_in_documented_order_and_optional_keys_only_when_set() {
        let users = SemanticEntity {
            name: "User".into(),
            table: "users".into(),
            description: Some("People.".into()),
            synonyms: strings(&["users", "user"]),
            dimensions: vec![
                SemanticDimension {
                    name: "plan".into(),
                    column: "plan".into(),
                    kind: DimensionKind::Categorical,
                    grain: None,
                    values: Some(strings(&["free", "pro"])),
                    description: Some("The plan.".into()),
                    synonyms: Some(strings(&["tier"])),
                },
                SemanticDimension {
                    name: "signup_date".into(),
                    column: "signup_date".into(),
                    kind: DimensionKind::Time,
                    grain: Some(TimeGrain::Day),
                    values: None,
                    description: None,
                    synonyms: None,
                },
            ],
            measures: vec![
                SemanticMeasure {
                    name: "users_count".into(),
                    agg: Aggregation::Count,
                    column: None,
                    grain: "users".into(),
                    description: None,
                    synonyms: None,
                },
                SemanticMeasure {
                    name: "sum_amount".into(),
                    agg: Aggregation::Sum,
                    column: Some("amount".into()),
                    grain: "users".into(),
                    description: Some("Money.".into()),
                    synonyms: Some(strings(&["revenue"])),
                },
            ],
            belongs_to: strings(&["Plan"]),
            has_many: strings(&["Payment"]),
            has_one: Vec::new(),
        };
        let bare = SemanticEntity {
            name: "Plan".into(),
            table: "plans".into(),
            description: None,
            synonyms: Vec::new(),
            dimensions: Vec::new(),
            measures: Vec::new(),
            belongs_to: Vec::new(),
            has_many: Vec::new(),
            has_one: strings(&["User"]),
        };
        let model = SemanticModel {
            entities: vec![users, bare],
        };

        assert_eq!(
            render(|out| write_model(out, &model)),
            concat!(
                r#"{"entities":[{"name":"User","table":"users","description":"People.","#,
                r#""synonyms":["users","user"],"dimensions":["#,
                r#"{"name":"plan","column":"plan","kind":"categorical","values":["free","pro"],"#,
                r#""description":"The plan.","synonyms":["tier"]},"#,
                r#"{"name":"signup_date","column":"signup_date","kind":"time","grain":"day"}],"#,
                r#""measures":[{"name":"users_count","agg":"count","grain":"users"},"#,
                r#"{"name":"sum_amount","agg":"sum","column":"amount","grain":"users","#,
                r#""description":"Money.","synonyms":["revenue"]}],"#,
                r#""belongsTo":["Plan"],"hasMany":["Payment"],"hasOne":[]},"#,
                r#"{"name":"Plan","table":"plans","synonyms":[],"dimensions":[],"measures":[],"#,
                r#""belongsTo":[],"hasMany":[],"hasOne":["User"]}]}"#,
                "\n"
            )
        );
        assert_eq!(
            render(|out| write_model(out, &SemanticModel::default())),
            "{\"entities\":[]}\n"
        );
    }

    #[test]
    fn resolve_keys_are_in_documented_order_with_the_formatted_target() {
        let target = |column: Option<&str>, metric: Option<&str>| TermTarget {
            entity: "User".into(),
            table: "users".into(),
            column: column.map(str::to_string),
            metric: metric.map(str::to_string),
        };
        let entries = [
            TermEntry {
                term: "plan".into(),
                kind: TermKind::Dimension,
                target: target(Some("plan"), None),
                text: "plan categorical dimension of User".into(),
            },
            TermEntry {
                term: "revenue".into(),
                kind: TermKind::Synonym,
                target: target(None, Some("sum_amount")),
                text: "revenue sum_amount measure of User".into(),
            },
            TermEntry {
                term: "User".into(),
                kind: TermKind::Entity,
                target: target(None, None),
                text: "User users".into(),
            },
        ];
        let matches: Vec<ResolvedTerm<'_>> = entries
            .iter()
            .zip([1.0 / 61.0, 0.5, 0.25])
            .map(|(entry, score)| ResolvedTerm { entry, score })
            .collect();

        assert_eq!(
            render(|out| write_matches(out, &matches)),
            concat!(
                r#"{"matches":[{"term":"plan","kind":"dimension","#,
                r#""target":{"entity":"User","table":"users","column":"plan"},"#,
                r#""resolvesTo":"users.plan","score":0.01639344262295082},"#,
                r#"{"term":"revenue","kind":"synonym","#,
                r#""target":{"entity":"User","table":"users","metric":"sum_amount"},"#,
                r#""resolvesTo":"sum_amount","score":0.5},"#,
                r#"{"term":"User","kind":"entity","target":{"entity":"User","table":"users"},"#,
                r#""resolvesTo":"users","score":0.25}]}"#,
                "\n"
            )
        );
        assert_eq!(render(|out| write_matches(out, &[])), "{\"matches\":[]}\n");
    }
}
