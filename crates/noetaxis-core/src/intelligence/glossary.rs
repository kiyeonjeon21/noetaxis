//! Glossary curation: business terms turned into descriptions and synonyms on the
//! semantic model, grounded on the real schema.
//!
//! A port of the TypeScript implementation's `src/core/discovery/glossary.ts`.
//! Entries that name a table or column the model does not have, or whose
//! confidence is below the floor, are dropped.

use serde_json::{Map, Value};

use super::semantic::{SemanticDimension, SemanticEntity, SemanticMeasure, SemanticModel};
use crate::error::{Error, Result};

/// The minimum confidence for a glossary entry to be applied; an entry at
/// exactly this confidence is applied.
pub const CONFIDENCE_FLOOR: f64 = 0.5;

/// One business term.
#[derive(Debug, Clone, PartialEq)]
pub struct GlossaryEntry {
    /// The term, trimmed and never blank.
    pub term: String,
    /// The definition, trimmed; an empty one sets no description.
    pub definition: String,
    /// The synonyms, as the entry states them.
    pub synonyms: Vec<String>,
    /// The schema object the term describes; an entry without one is never
    /// applied.
    pub maps_to: Option<GlossaryMapping>,
    /// The confidence, from 0 to 1.
    pub confidence: f64,
    /// Where the term came from; carried and never used.
    pub source: Option<String>,
}

/// The schema object a glossary entry describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlossaryMapping {
    /// The bare table name.
    pub table: String,
    /// The column, or `None` for the table's entity.
    pub column: Option<String>,
}

/// The field a glossary entry changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppliedField {
    /// The description was set.
    Description,
    /// Synonyms were added.
    Synonyms,
}

impl AppliedField {
    /// `description` or `synonyms`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Description => "description",
            Self::Synonyms => "synonyms",
        }
    }
}

/// One change [`merge_glossary`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedChange {
    /// `<table>.<column>` for a column-level change, the entity name for an
    /// entity-level change.
    pub target: String,
    /// The field that changed.
    pub field: AppliedField,
    /// The description, or the added synonyms joined with `, `.
    pub value: String,
}

/// The model with a glossary merged, and what the merge changed.
#[derive(Debug, Clone, PartialEq)]
pub struct MergedGlossary {
    /// The new model.
    pub model: SemanticModel,
    /// Every change, in entry order.
    pub applied: Vec<AppliedChange>,
}

/// Whether JavaScript's `String.prototype.trim` removes `character`: Unicode
/// white space except U+0085, and the byte order mark U+FEFF.
fn is_js_whitespace(character: char) -> bool {
    character == '\u{FEFF}' || (character.is_whitespace() && character != '\u{85}')
}

/// `text` trimmed as JavaScript trims it.
pub(super) fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// `text` trimmed, without a surrounding Markdown code fence such as
/// ```` ```json ```` and its closing ```` ``` ````, as the oracle's
/// `stripSqlFences` removes it.
fn strip_fences(text: &str) -> &str {
    let mut stripped = js_trim(text);
    if let Some(rest) = stripped.strip_prefix("```") {
        let rest = rest.trim_start_matches(|character: char| character.is_ascii_alphabetic());
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        stripped = rest.strip_suffix("```").unwrap_or(rest);
    }
    js_trim(stripped)
}

/// Parses a model's JSON array of glossary entries, optionally inside a
/// Markdown code fence, into a clean list.
///
/// Invalid JSON or a value that is not an array gives no entry.
/// An item that is not an object or whose `term` is not a non-blank string is
/// skipped; `term` and `definition` are trimmed, a missing definition is empty;
/// only the string items of `synonyms` are kept; `mapsTo` is kept only when it
/// is an object with a string `table`, with its `column` when that is a string;
/// a `confidence` that is not a number is [`CONFIDENCE_FLOOR`]; `source` is kept
/// when it is a string.
pub fn parse_glossary(text: &str) -> Vec<GlossaryEntry> {
    match serde_json::from_str::<Value>(strip_fences(text)) {
        Ok(Value::Array(items)) => entries_from(&items),
        _ => Vec::new(),
    }
}

/// Parses a glossary file: an object whose `entries` is an array of entries,
/// other keys ignored, or a bare array of entries.
///
/// Entries are read with the field rules of [`parse_glossary`].
/// Invalid JSON and any other shape are an [`Error::Config`] whose field is the
/// JSON path at fault.
pub fn parse_glossary_document(text: &str) -> Result<Vec<GlossaryEntry>> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| Error::config("$", format!("invalid JSON: {error}")))?;
    match &value {
        Value::Array(items) => Ok(entries_from(items)),
        Value::Object(fields) => match fields.get("entries") {
            Some(Value::Array(items)) => Ok(entries_from(items)),
            Some(_) => Err(Error::config("$.entries", "expected an array of entries")),
            None => Err(Error::config(
                "$",
                "missing required key \"entries\" of a glossary document",
            )),
        },
        _ => Err(Error::config(
            "$",
            "expected an object with \"entries\" or an array of entries",
        )),
    }
}

/// The entries of `items`, read with the field rules of [`parse_glossary`].
fn entries_from(items: &[Value]) -> Vec<GlossaryEntry> {
    items
        .iter()
        .filter_map(|item| match item {
            Value::Object(fields) => entry_from(fields),
            _ => None,
        })
        .collect()
}

/// One entry, or `None` when it has no term.
fn entry_from(fields: &Map<String, Value>) -> Option<GlossaryEntry> {
    let text = |name: &str| fields.get(name).and_then(Value::as_str);
    let term = js_trim(text("term").unwrap_or_default());
    if term.is_empty() {
        return None;
    }
    let maps_to = match fields.get("mapsTo") {
        Some(Value::Object(mapping)) => {
            mapping
                .get("table")
                .and_then(Value::as_str)
                .map(|table| GlossaryMapping {
                    table: table.to_string(),
                    column: mapping
                        .get("column")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
        }
        _ => None,
    };
    Some(GlossaryEntry {
        term: term.to_string(),
        definition: js_trim(text("definition").unwrap_or_default()).to_string(),
        synonyms: match fields.get("synonyms") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        },
        maps_to,
        confidence: fields
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(CONFIDENCE_FLOOR),
        source: text("source").map(str::to_string),
    })
}

/// A model object a glossary entry annotates.
enum Target<'a> {
    Entity(&'a mut SemanticEntity),
    Dimension(&'a mut SemanticDimension),
    Measure(&'a mut SemanticMeasure),
}

impl Target<'_> {
    fn description(&mut self) -> &mut Option<String> {
        match self {
            Self::Entity(entity) => &mut entity.description,
            Self::Dimension(dimension) => &mut dimension.description,
            Self::Measure(measure) => &mut measure.description,
        }
    }

    /// The synonyms, created empty on a dimension or measure that has none.
    fn synonyms(&mut self) -> &mut Vec<String> {
        match self {
            Self::Entity(entity) => &mut entity.synonyms,
            Self::Dimension(dimension) => dimension.synonyms.get_or_insert_with(Vec::new),
            Self::Measure(measure) => measure.synonyms.get_or_insert_with(Vec::new),
        }
    }

    /// Adds every synonym, trimmed, unless it is blank, `own` or already there;
    /// returns the ones added.
    fn add_synonyms(&mut self, own: &str, synonyms: &[String]) -> Vec<String> {
        let mut added = Vec::new();
        for synonym in synonyms {
            let clean = js_trim(synonym);
            if clean.is_empty() || clean == own {
                continue;
            }
            let list = self.synonyms();
            if list.iter().any(|existing| existing == clean) {
                continue;
            }
            list.push(clean.to_string());
            added.push(clean.to_string());
        }
        added
    }
}

/// Applies `entries` to a copy of `model`: descriptions and synonyms on the
/// entity, dimension or measure each entry maps to.
///
/// An entry is dropped when its confidence is below `floor`, when it has no
/// mapping, when its table is no entity's table, or when its column is neither a
/// dimension's nor a measure's column; an entry without a column, or with an
/// empty one, maps to the entity.
/// A column is looked up among the dimensions first, then among the measures,
/// which is how a term reaches a numeric column.
/// A definition becomes the description only when the target has none.
/// Synonyms are trimmed and added unless blank, already present, or the
/// target's own name: the column for a dimension or measure, the entity name for
/// an entity.
pub fn merge_glossary(
    model: &SemanticModel,
    entries: &[GlossaryEntry],
    floor: f64,
) -> MergedGlossary {
    let mut next = model.clone();
    let mut applied = Vec::new();

    for entry in entries {
        if entry.confidence < floor {
            continue;
        }
        let Some(mapping) = &entry.maps_to else {
            continue;
        };
        // The last entity of a table, as a JavaScript `Map` keyed by table keeps
        // it.
        let Some(entity) = next
            .entities
            .iter_mut()
            .rev()
            .find(|entity| entity.table == mapping.table)
        else {
            continue;
        };

        let column = mapping
            .column
            .as_deref()
            .filter(|column| !column.is_empty());
        let label = match column {
            Some(column) => format!("{}.{column}", entity.table),
            None => entity.name.clone(),
        };
        let own = mapping
            .column
            .clone()
            .unwrap_or_else(|| entity.name.clone());
        let target = match column {
            None => Some(Target::Entity(entity)),
            Some(column) => {
                match entity
                    .dimensions
                    .iter()
                    .position(|dimension| dimension.column == column)
                {
                    Some(index) => entity.dimensions.get_mut(index).map(Target::Dimension),
                    None => entity
                        .measures
                        .iter_mut()
                        .find(|measure| measure.column.as_deref() == Some(column))
                        .map(Target::Measure),
                }
            }
        };
        let Some(mut target) = target else {
            continue;
        };

        let description = target.description();
        if !entry.definition.is_empty() && description.as_deref().is_none_or(str::is_empty) {
            *description = Some(entry.definition.clone());
            applied.push(AppliedChange {
                target: label.clone(),
                field: AppliedField::Description,
                value: entry.definition.clone(),
            });
        }
        let added = target.add_synonyms(&own, &entry.synonyms);
        if !added.is_empty() {
            applied.push(AppliedChange {
                target: label,
                field: AppliedField::Synonyms,
                value: added.join(", "),
            });
        }
    }

    MergedGlossary {
        model: next,
        applied,
    }
}

#[cfg(test)]
mod tests {
    use super::super::semantic::{Aggregation, DimensionKind};
    use super::*;

    fn entry(
        term: &str,
        definition: &str,
        synonyms: &[&str],
        maps_to: (&str, Option<&str>),
        confidence: f64,
    ) -> GlossaryEntry {
        GlossaryEntry {
            term: term.into(),
            definition: definition.into(),
            synonyms: synonyms.iter().map(|s| (*s).to_string()).collect(),
            maps_to: Some(GlossaryMapping {
                table: maps_to.0.into(),
                column: maps_to.1.map(str::to_string),
            }),
            confidence,
            source: None,
        }
    }

    fn measure(name: &str, agg: Aggregation, column: Option<&str>) -> SemanticMeasure {
        SemanticMeasure {
            name: name.into(),
            agg,
            column: column.map(str::to_string),
            grain: "users".into(),
            description: None,
            synonyms: None,
        }
    }

    /// The oracle's `MODEL`: a `users` entity with a `plan` dimension, a count
    /// and a sum over the opaque money column `amt_c`.
    fn users_model() -> SemanticModel {
        SemanticModel {
            entities: vec![SemanticEntity {
                name: "User".into(),
                table: "users".into(),
                description: None,
                synonyms: vec!["users".into()],
                dimensions: vec![SemanticDimension {
                    name: "plan".into(),
                    column: "plan".into(),
                    kind: DimensionKind::Categorical,
                    grain: None,
                    values: None,
                    description: None,
                    synonyms: None,
                }],
                measures: vec![
                    measure("users_count", Aggregation::Count, None),
                    measure("sum_amt_c", Aggregation::Sum, Some("amt_c")),
                ],
                belongs_to: Vec::new(),
                has_many: Vec::new(),
                has_one: Vec::new(),
            }],
        }
    }

    /// Oracle: "parseGlossary parses a fenced JSON array and coerces defaults".
    #[test]
    fn parse_glossary_parses_a_fenced_json_array_and_coerces_defaults() {
        let raw = "```json\n[{\"term\":\"MRR\",\"definition\":\"d\",\"mapsTo\":{\"table\":\"users\",\"column\":\"plan\"}},{\"nope\":1},\"bad\"]\n```";
        let entries = parse_glossary(raw);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].term, "MRR");
        assert!(entries[0].synonyms.is_empty());
        assert_eq!(entries[0].confidence, 0.5);
        assert_eq!(
            entries[0].maps_to,
            Some(GlossaryMapping {
                table: "users".into(),
                column: Some("plan".into())
            })
        );
    }

    /// Oracle: "parseGlossary returns [] on non-JSON".
    #[test]
    fn parse_glossary_returns_nothing_on_non_json() {
        assert!(parse_glossary("sorry, no JSON here").is_empty());
        assert!(parse_glossary("{\"term\": \"x\"}").is_empty());
    }

    #[test]
    fn parse_glossary_applies_every_field_rule() {
        let entries = parse_glossary(
            r#"  [
              {"term": "  ARR ", "definition": "  annual ", "synonyms": ["a", 1, " b "],
               "mapsTo": {"table": "t", "column": 3}, "confidence": 0.2, "source": "doc.md"},
              {"term": "   "},
              {"term": 5},
              [1],
              null,
              {"term": "x", "mapsTo": {"column": "c"}, "confidence": "high", "synonyms": "s"},
              {"term": "y", "mapsTo": ["t"], "definition": 7}
            ]  "#,
        );
        assert_eq!(entries.len(), 3);
        let arr = &entries[0];
        assert_eq!(
            (arr.term.as_str(), arr.definition.as_str()),
            ("ARR", "annual")
        );
        // Synonyms keep their spelling; merging trims them.
        assert_eq!(arr.synonyms, ["a", " b "]);
        assert_eq!(
            arr.maps_to,
            Some(GlossaryMapping {
                table: "t".into(),
                column: None
            })
        );
        assert_eq!(arr.confidence, 0.2);
        assert_eq!(arr.source.as_deref(), Some("doc.md"));

        let x = &entries[1];
        assert_eq!(x.maps_to, None);
        assert_eq!(x.confidence, CONFIDENCE_FLOOR);
        assert!(x.synonyms.is_empty());
        assert_eq!(entries[2].maps_to, None);
        assert_eq!(entries[2].definition, "");

        // A fence without a language, and with no newline after it.
        assert_eq!(parse_glossary("```[{\"term\":\"t\"}]```").len(), 1);
        assert_eq!(
            parse_glossary("\u{FEFF}```\n[{\"term\":\"t\"}]\n```\n").len(),
            1
        );
    }

    #[test]
    fn parse_glossary_document_accepts_an_object_or_a_bare_array() {
        let document = parse_glossary_document(
            r#"{"generatedAt": 0, "note": "n", "entries": [{"term": "t", "confidence": 0.9}, 1], "applied": []}"#,
        )
        .unwrap();
        assert_eq!(document.len(), 1);
        assert_eq!(document[0].confidence, 0.9);
        assert_eq!(
            parse_glossary_document(r#"[{"term": " t "}]"#).unwrap()[0].term,
            "t"
        );

        for (text, path) in [
            ("not json", "$"),
            ("```json\n[]\n```", "$"),
            ("{}", "$"),
            ("{\"entries\": {}}", "$.entries"),
            ("\"entries\"", "$"),
            ("null", "$"),
        ] {
            match parse_glossary_document(text) {
                Err(Error::Config { field, .. }) => assert_eq!(field, path, "{text}"),
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    /// Oracle: "mergeGlossary applies descriptions + synonyms and grounds on the
    /// schema".
    #[test]
    fn merge_glossary_applies_descriptions_and_synonyms_and_grounds_on_the_schema() {
        let original = users_model();
        let merged = merge_glossary(
            &original,
            &[
                entry("tier", "The plan.", &[], ("users", Some("plan")), 0.9),
                entry(
                    "account",
                    "A user.",
                    &["member", "customer"],
                    ("users", None),
                    0.9,
                ),
                // Dropped: unknown table.
                entry("ghost", "x", &[], ("nope", None), 0.9),
                // Dropped: unknown column.
                entry("col", "y", &[], ("users", Some("unknown")), 0.9),
                // Dropped: low confidence.
                entry("weak", "z", &[], ("users", None), 0.2),
            ],
            CONFIDENCE_FLOOR,
        );
        let user = &merged.model.entities[0];
        assert_eq!(user.description.as_deref(), Some("A user."));
        assert_eq!(user.synonyms, ["users", "member", "customer"]);
        assert_eq!(user.dimensions[0].description.as_deref(), Some("The plan."));
        // The original model is untouched.
        assert_eq!(original, users_model());
        assert_eq!(
            merged.applied,
            [
                AppliedChange {
                    target: "users.plan".into(),
                    field: AppliedField::Description,
                    value: "The plan.".into(),
                },
                AppliedChange {
                    target: "User".into(),
                    field: AppliedField::Description,
                    value: "A user.".into(),
                },
                AppliedChange {
                    target: "User".into(),
                    field: AppliedField::Synonyms,
                    value: "member, customer".into(),
                },
            ]
        );
    }

    /// Oracle: "mergeGlossary does not overwrite an existing description".
    #[test]
    fn merge_glossary_does_not_overwrite_an_existing_description() {
        let mut seeded = users_model();
        seeded.entities[0].description = Some("Original.".into());
        let merged = merge_glossary(
            &seeded,
            &[entry("u", "New.", &[], ("users", None), 1.0)],
            CONFIDENCE_FLOOR,
        );
        assert_eq!(
            merged.model.entities[0].description.as_deref(),
            Some("Original.")
        );
        assert!(merged.applied.is_empty());
    }

    /// Oracle: "mergeGlossary annotates a measure, so money terms are no longer
    /// dropped".
    #[test]
    fn merge_glossary_annotates_a_measure_so_money_terms_are_no_longer_dropped() {
        let original = users_model();
        let merged = merge_glossary(
            &original,
            &[entry(
                "revenue",
                "Money billed to customers.",
                &["net revenue", "billings"],
                ("users", Some("amt_c")),
                0.9,
            )],
            CONFIDENCE_FLOOR,
        );
        let measure = &merged.model.entities[0].measures[1];
        assert_eq!(
            measure.description.as_deref(),
            Some("Money billed to customers.")
        );
        assert_eq!(
            measure.synonyms,
            Some(vec!["net revenue".into(), "billings".into()])
        );
        assert!(
            merged
                .applied
                .iter()
                .any(|c| c.target == "users.amt_c" && c.field == AppliedField::Synonyms)
        );
        assert_eq!(original.entities[0].measures[1].synonyms, None);
    }

    /// Oracle: "mergeGlossary adds dimension synonyms and skips its own column
    /// name".
    #[test]
    fn merge_glossary_adds_dimension_synonyms_and_skips_its_own_column_name() {
        let merged = merge_glossary(
            &users_model(),
            &[entry(
                "tier",
                "The subscription tier.",
                &["tier", "plan", " ", " tier "],
                ("users", Some("plan")),
                0.9,
            )],
            CONFIDENCE_FLOOR,
        );
        assert_eq!(
            merged.model.entities[0].dimensions[0].synonyms,
            Some(vec!["tier".into()])
        );
    }

    #[test]
    fn the_confidence_floor_is_inclusive() {
        let at_floor = entry("a", "At the floor.", &[], ("users", None), 0.5);
        let below = entry("b", "Below.", &["below"], ("users", None), 0.499);
        let merged = merge_glossary(&users_model(), &[below.clone(), at_floor], CONFIDENCE_FLOOR);
        let user = &merged.model.entities[0];
        assert_eq!(user.description.as_deref(), Some("At the floor."));
        assert_eq!(user.synonyms, ["users"]);

        // A caller's floor replaces the default.
        let merged = merge_glossary(&users_model(), &[below], 0.4);
        assert_eq!(
            merged.model.entities[0].description.as_deref(),
            Some("Below.")
        );
    }

    #[test]
    fn unknown_tables_columns_and_count_measures_are_dropped() {
        let merged = merge_glossary(
            &users_model(),
            &[
                entry("a", "x", &["s"], ("customers", None), 1.0),
                entry("b", "x", &["s"], ("users", Some("missing")), 1.0),
                // A count measure has no column, so nothing can name it.
                entry("c", "x", &["s"], ("users", Some("users_count")), 1.0),
                GlossaryEntry {
                    maps_to: None,
                    ..entry("d", "x", &["s"], ("users", None), 1.0)
                },
            ],
            CONFIDENCE_FLOOR,
        );
        assert_eq!(merged.model, users_model());
        assert!(merged.applied.is_empty());
    }

    #[test]
    fn an_empty_column_maps_to_the_entity_with_an_empty_own_name() {
        let merged = merge_glossary(
            &users_model(),
            &[entry(
                "u",
                "",
                &["User", "people"],
                ("users", Some("")),
                1.0,
            )],
            CONFIDENCE_FLOOR,
        );
        let user = &merged.model.entities[0];
        // The own name is the empty column, so the entity name is not skipped,
        // and an empty definition sets nothing.
        assert_eq!(user.synonyms, ["users", "User", "people"]);
        assert_eq!(user.description, None);
        assert_eq!(merged.applied[0].target, "User");
    }
}
