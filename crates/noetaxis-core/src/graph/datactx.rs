//! The import of a `.datactx` folder that the TypeScript oracle's `inspect`
//! wrote: one pure parser per file, over its JSON text, and [`build_import`],
//! which turns the parsed files into one recording run, the verdicts to
//! record as decisions and the glossary terms to store.
//! `GraphStore::import_datactx` writes the result in one transaction.
//!
//! Nothing here reads a file or links an engine; the caller reads the files.
//! ADR 0015 records the decisions, and `docs/migration/datactx-format.md`
//! describes the files.
//!
//! # Files
//!
//! [`SCHEMA`], [`RELATIONSHIPS`] and [`SEMANTIC_MODEL`] are required;
//! [`VERDICTS`] and [`GLOSSARY`] are optional.
//! Every other file of a folder, such as `term-embeddings.json`,
//! `semantic-model.yaml`, `inspect-summary.md`, `okf/` and `evals/`, is
//! derived from these and is never read.
//!
//! Each parser refuses, with [`Error::Config`] whose field is the JSON path at
//! fault:
//!
//! - invalid JSON, at `$`;
//! - a wrong shape: a value of another type, or a missing required key;
//! - a top-level `version`, `schemaVersion` or `formatVersion`: the format has
//!   no version field, so a file that declares one is of a version this build
//!   does not support;
//! - in every file but verdicts.json, a `status`, `decision` or `verdict` key
//!   on an item (a table, a column, a relationship, an entity, a dimension, a
//!   measure or a glossary entry): only verdicts.json records decisions, so
//!   such an approval claim is refused rather than ignored.
//!
//! Any other unknown key is ignored, except in verdicts.json, which
//! [`parse_verdicts`] reads strictly.
//!
//! - schema.json: a non-negative integer `generatedAt` and `tables`, each with
//!   a string `tableName`, unique in the file, non-negative integers
//!   `rowCount` and `columnCount`, and `columns`, each with the strings `name`
//!   and `type`, `kind` (`numeric`, `date`, `boolean`, `text` or `other`), a
//!   non-negative integer `nullCount`, a number `nullPercent`, `distinctCount`
//!   a non-negative integer or `null`, `min` and `max` a number, a string or
//!   `null`, `avg` a number or `null`, and `topValues`, each a string `value`
//!   and a non-negative integer `count`.
//! - relationships.json: a non-negative integer `generatedAt` and
//!   `relationships`, each with `from` and `to` (string `table` and
//!   `column`), an integer `confidence` from 0 to 100, `cardinality`
//!   (`many-to-one` or `one-to-one`) and `signals`, the four numbers
//!   `valueOverlap`, `nameSimilarity`, `typeMatch` and `cardinalityShape`.
//! - semantic-model.json: a non-negative integer `generatedAt` and `entities`,
//!   each with the strings `name`, unique in the file, and `table`, an
//!   optional string `description`, the string arrays `synonyms`,
//!   `belongsTo`, `hasMany` and `hasOne`, and `dimensions` and `measures`.
//!   A dimension has the strings `name` and `column`, `kind` (`categorical` or
//!   `time`), an optional `grain` (`day`), optional string arrays `values` and
//!   `synonyms` and an optional string `description`; a measure has the
//!   strings `name` and `grain`, `agg` (`count` or `sum`), an optional string
//!   `column`, an optional string `description` and an optional string array
//!   `synonyms`.
//! - verdicts.json: as [`parse_verdicts`] reads it.
//! - glossary.json: an object with an optional non-negative integer
//!   `generatedAt` and `entries`, each with a non-blank string `term`, an
//!   optional string `definition` (default empty), an optional string array
//!   `synonyms` (default empty), an optional `mapsTo` (a string `table` and an
//!   optional string `column`), an optional number `confidence` (default 0.5)
//!   and an optional string `source`; `term` and `definition` are trimmed.
//!
//! # The import
//!
//! [`build_import`] turns the files into a [`DatactxImport`] for a source,
//! every table in the schema [`IMPORT_SCHEMA`], with the node identifiers,
//! edge kinds and property shapes a recording run writes, so the view, the
//! semantic model read back from a graph and traversal work unchanged:
//!
//! - the source node, declared, and per table of schema.json its table node
//!   and its column nodes, observed, with the oracle's profile facts under
//!   `profile` (every statistic `exact`, a column's `nullable` and `ordinal`
//!   `null`, and `distinctCount` `null` where the file has it so), joined by
//!   `contains` and `has-column` edges;
//! - per relationship of relationships.json, a relationship node, inferred,
//!   with the provenance `inference` and the file's `generatedAt` as its
//!   `observedAt`, joined to its columns by `from-column` and `to-column`
//!   edges;
//! - per override of verdicts.json whose key is not rejected, a relationship
//!   node, inferred, with the provenance `override`, upserted by key: it
//!   replaces the relationship of the same key in place or is appended;
//! - per entity of semantic-model.json, its entity, dimension and measure
//!   nodes, inferred, with `describes-table`, `has-dimension` and
//!   `has-measure` edges, then the `belongs-to`, `has-many` and `has-one`
//!   edges between entities.
//!
//! Every node and edge carries `importedFrom`, `{"file", "generatedAt"}`: the
//! file it came from and that file's `generatedAt`, `null` for verdicts.json,
//! which has none; an edge has the `importedFrom` of the node it starts at.
//! The run is observed at schema.json's `generatedAt`, which is also when the
//! verdicts are decided.
//!
//! A relationship whose table or column schema.json does not hold, an entity
//! whose table it does not hold, a dimension or measure whose column that
//! table does not have, an association naming no entity of the model, and a
//! verdict key that is not `from_table.from_column->to_table.to_column` are
//! refused with a [`FileError`] naming the referencing file and its JSON
//! path.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use super::model::{EdgeKind, Node, NodeId, RunSnapshot, Status};
use super::record::{Builder, column_node, dimension_node, entity_node, measure_node, table_node};
use crate::error::{Error, Result};
use crate::ident::{SchemaId, SourceId, TableId};
use crate::intelligence::{
    Aggregation, Cardinality, ColumnExactness, ColumnKind, ColumnProfile, DimensionKind, Endpoint,
    Exactness, GLOSSARY_CONFIDENCE_FLOOR, GlossaryEntry, GlossaryMapping, OverrideEndpoint,
    OverrideRelationship, ParsedVerdicts, Provenance, Relationship, RelationshipKind, Scalar,
    SemanticDimension, SemanticEntity, SemanticMeasure, SemanticModel, Signals, TableProfile,
    TimeGrain, TopValue, Verdict, parse_verdicts,
};

/// The profiles of the tables, required.
pub const SCHEMA: &str = "schema.json";
/// The relationships, after the oracle applied the verdicts, required.
pub const RELATIONSHIPS: &str = "relationships.json";
/// The semantic model, required.
pub const SEMANTIC_MODEL: &str = "semantic-model.json";
/// The user's verdicts and overrides, optional.
pub const VERDICTS: &str = "verdicts.json";
/// The glossary, optional.
pub const GLOSSARY: &str = "glossary.json";

/// The files an import requires, in the order they are validated.
pub const REQUIRED_FILES: [&str; 3] = [SCHEMA, RELATIONSHIPS, SEMANTIC_MODEL];
/// The files an import reads when they exist, validated after the required
/// ones, in this order.
pub const OPTIONAL_FILES: [&str; 2] = [VERDICTS, GLOSSARY];

/// The schema every imported table belongs to, as for every file source.
pub const IMPORT_SCHEMA: &str = "main";

/// Who an imported decision is recorded by.
pub const RECORDED_BY: &str = "import:verdicts.json";

/// The top-level keys that declare a version, which the format does not have.
const VERSION_KEYS: [&str; 3] = ["version", "schemaVersion", "formatVersion"];

/// The keys of an item that would claim a decision.
const CLAIM_KEYS: [&str; 3] = ["status", "decision", "verdict"];

/// The texts of the files of a `.datactx` folder, as the caller read them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatactxTexts<'a> {
    /// schema.json.
    pub schema: &'a str,
    /// relationships.json.
    pub relationships: &'a str,
    /// semantic-model.json.
    pub semantic_model: &'a str,
    /// verdicts.json, when the folder holds it.
    pub verdicts: Option<&'a str>,
    /// glossary.json, when the folder holds it.
    pub glossary: Option<&'a str>,
}

/// The parsed files of a `.datactx` folder.
#[derive(Debug, Clone, PartialEq)]
pub struct DatactxFiles {
    /// schema.json.
    pub schema: SchemaFile,
    /// relationships.json.
    pub relationships: RelationshipsFile,
    /// semantic-model.json.
    pub semantic_model: SemanticModelFile,
    /// verdicts.json, when the folder holds it.
    pub verdicts: Option<ParsedVerdicts>,
    /// glossary.json, when the folder holds it.
    pub glossary: Option<GlossaryFile>,
}

/// schema.json: the profile of every table.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaFile {
    /// When the oracle wrote it, in Unix milliseconds.
    pub generated_at: u64,
    /// The tables, in file order.
    pub tables: Vec<SchemaTable>,
}

/// The profile of one table of schema.json.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaTable {
    /// The bare table name.
    pub name: String,
    /// The number of rows.
    pub row_count: u64,
    /// The number of columns.
    pub column_count: usize,
    /// The columns, in file order.
    pub columns: Vec<SchemaColumn>,
}

/// The profile of one column of schema.json.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaColumn {
    /// The column name.
    pub name: String,
    /// The type the oracle's engine reports.
    pub declared_type: String,
    /// The kind.
    pub kind: ColumnKind,
    /// The number of NULL values.
    pub null_count: u64,
    /// The percentage of NULL values.
    pub null_percent: f64,
    /// The number of distinct values, `None` when the oracle could not count
    /// them.
    pub distinct_count: Option<u64>,
    /// The smallest value.
    pub min: Option<Scalar>,
    /// The largest value.
    pub max: Option<Scalar>,
    /// The average.
    pub avg: Option<f64>,
    /// The most frequent values.
    pub top_values: Vec<TopValue>,
}

/// relationships.json: the relationships after the oracle's verdicts.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationshipsFile {
    /// When the oracle wrote it, in Unix milliseconds.
    pub generated_at: u64,
    /// The relationships, with bare table names, in file order.
    pub relationships: Vec<OverrideRelationship>,
}

/// semantic-model.json: the semantic model.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticModelFile {
    /// When the oracle wrote it, in Unix milliseconds.
    pub generated_at: u64,
    /// The model.
    pub model: SemanticModel,
}

/// glossary.json: the business terms.
#[derive(Debug, Clone, PartialEq)]
pub struct GlossaryFile {
    /// When it was written, in Unix milliseconds, when it says so.
    pub generated_at: Option<u64>,
    /// The entries, in file order.
    pub entries: Vec<GlossaryEntry>,
}

/// What one import of a `.datactx` folder writes.
#[derive(Debug, Clone, PartialEq)]
pub struct DatactxImport {
    /// The recording run of schema.json, relationships.json, the overrides of
    /// verdicts.json and semantic-model.json, observed at schema.json's
    /// `generatedAt`.
    pub snapshot: RunSnapshot,
    /// The verdicts of verdicts.json, by `relationshipKey`, each recorded as a
    /// decision decided at the snapshot's observation time.
    pub verdicts: BTreeMap<String, Verdict>,
    /// glossary.json, whose entries become glossary terms.
    pub glossary: Option<GlossaryFile>,
}

/// An error of one file of a `.datactx` folder: the file and, for a
/// [`Error::Config`], the JSON path at fault in it.
#[derive(Debug)]
pub struct FileError {
    /// The file name, one of [`REQUIRED_FILES`] and [`OPTIONAL_FILES`].
    pub file: &'static str,
    /// What is wrong.
    pub error: Error,
}

impl FileError {
    fn new(file: &'static str, error: Error) -> Self {
        Self { file, error }
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.error {
            Error::Config { field, message } => write!(f, "{}: {field}: {message}", self.file),
            other => write!(f, "{}: {other}", self.file),
        }
    }
}

impl std::error::Error for FileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Parses every file of `texts`, the required ones and then the optional
/// ones in the order of [`REQUIRED_FILES`] and [`OPTIONAL_FILES`], and
/// returns the first error with its file.
pub fn parse_files(texts: &DatactxTexts<'_>) -> Result<DatactxFiles, FileError> {
    let schema = parse_schema_file(texts.schema).map_err(|error| FileError::new(SCHEMA, error))?;
    let relationships = parse_relationships_file(texts.relationships)
        .map_err(|error| FileError::new(RELATIONSHIPS, error))?;
    let semantic_model = parse_semantic_model_file(texts.semantic_model)
        .map_err(|error| FileError::new(SEMANTIC_MODEL, error))?;
    let verdicts = texts
        .verdicts
        .map(parse_verdicts_file)
        .transpose()
        .map_err(|error| FileError::new(VERDICTS, error))?;
    let glossary = texts
        .glossary
        .map(parse_glossary_file)
        .transpose()
        .map_err(|error| FileError::new(GLOSSARY, error))?;
    Ok(DatactxFiles {
        schema,
        relationships,
        semantic_model,
        verdicts,
        glossary,
    })
}

/// Parses schema.json; see the module documentation.
pub fn parse_schema_file(text: &str) -> Result<SchemaFile> {
    let value = document(text)?;
    let fields = top_level(&value)?;
    let generated_at = timestamp(fields, "$", "generatedAt")?;
    let mut tables = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (index, value) in array(fields, "$", "tables")?.iter().enumerate() {
        let path = format!("$.tables[{index}]");
        let table = parse_table(value, &path)?;
        if let Some(first) = seen.insert(table.name.clone(), index) {
            return Err(Error::config(
                format!("{path}.tableName"),
                format!(
                    "the table name `{}` is already used by $.tables[{first}]",
                    table.name
                ),
            ));
        }
        tables.push(table);
    }
    Ok(SchemaFile {
        generated_at,
        tables,
    })
}

fn parse_table(value: &Value, path: &str) -> Result<SchemaTable> {
    let fields = item(value, path)?;
    let column_count = count(fields, path, "columnCount")?;
    let columns = array(fields, path, "columns")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_column(value, &format!("{path}.columns[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    Ok(SchemaTable {
        name: string(fields, path, "tableName")?,
        row_count: count(fields, path, "rowCount")?,
        column_count: usize::try_from(column_count).map_err(|_| {
            Error::config(
                format!("{path}.columnCount"),
                "the column count is too large",
            )
        })?,
        columns,
    })
}

fn parse_column(value: &Value, path: &str) -> Result<SchemaColumn> {
    let fields = item(value, path)?;
    let kind_value = required(fields, path, "kind")?;
    let kind = match kind_value.as_str() {
        Some("numeric") => ColumnKind::Numeric,
        Some("date") => ColumnKind::Date,
        Some("boolean") => ColumnKind::Boolean,
        Some("text") => ColumnKind::Text,
        Some("other") => ColumnKind::Other,
        _ => {
            return Err(expected(
                &format!("{path}.kind"),
                "\"numeric\", \"date\", \"boolean\", \"text\" or \"other\"",
                kind_value,
            ));
        }
    };
    let distinct_value = required(fields, path, "distinctCount")?;
    let distinct_count = match distinct_value {
        Value::Null => None,
        value => Some(value.as_u64().ok_or_else(|| {
            expected(
                &format!("{path}.distinctCount"),
                "a non-negative integer or null",
                value,
            )
        })?),
    };
    let avg_value = required(fields, path, "avg")?;
    let avg = match avg_value {
        Value::Null => None,
        value => Some(
            value
                .as_f64()
                .ok_or_else(|| expected(&format!("{path}.avg"), "a number or null", value))?,
        ),
    };
    let top_values = array(fields, path, "topValues")?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let path = format!("{path}.topValues[{index}]");
            let fields = object(value, &path)?;
            Ok(TopValue {
                value: string(fields, &path, "value")?,
                count: count(fields, &path, "count")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(SchemaColumn {
        name: string(fields, path, "name")?,
        declared_type: string(fields, path, "type")?,
        kind,
        null_count: count(fields, path, "nullCount")?,
        null_percent: number(fields, path, "nullPercent")?,
        distinct_count,
        min: scalar(required(fields, path, "min")?, &format!("{path}.min"))?,
        max: scalar(required(fields, path, "max")?, &format!("{path}.max"))?,
        avg,
        top_values,
    })
}

/// A minimum or maximum: `null`, a string, or a number, an integer when it
/// is one.
fn scalar(value: &Value, path: &str) -> Result<Option<Scalar>> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(Scalar::Text(text.clone()))),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Ok(Some(Scalar::Integer(i128::from(integer))))
            } else if let Some(integer) = number.as_u64() {
                Ok(Some(Scalar::Integer(i128::from(integer))))
            } else {
                number
                    .as_f64()
                    .map(|float| Some(Scalar::Float(float)))
                    .ok_or_else(|| expected(path, "a number, a string or null", value))
            }
        }
        other => Err(expected(path, "a number, a string or null", other)),
    }
}

/// Parses relationships.json; see the module documentation.
pub fn parse_relationships_file(text: &str) -> Result<RelationshipsFile> {
    let value = document(text)?;
    let fields = top_level(&value)?;
    let generated_at = timestamp(fields, "$", "generatedAt")?;
    let relationships = array(fields, "$", "relationships")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_relationship(value, &format!("$.relationships[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    Ok(RelationshipsFile {
        generated_at,
        relationships,
    })
}

fn parse_relationship(value: &Value, path: &str) -> Result<OverrideRelationship> {
    let fields = item(value, path)?;
    let endpoint = |side: &str| -> Result<OverrideEndpoint> {
        let value = required(fields, path, side)?;
        let path = format!("{path}.{side}");
        let fields = object(value, &path)?;
        Ok(OverrideEndpoint {
            table: string(fields, &path, "table")?,
            column: string(fields, &path, "column")?,
        })
    };
    let from = endpoint("from")?;
    let to = endpoint("to")?;

    let confidence_value = required(fields, path, "confidence")?;
    let confidence = confidence_value
        .as_u64()
        .filter(|confidence| *confidence <= 100)
        .and_then(|confidence| u32::try_from(confidence).ok())
        .ok_or_else(|| {
            expected(
                &format!("{path}.confidence"),
                "an integer from 0 to 100",
                confidence_value,
            )
        })?;

    let cardinality_value = required(fields, path, "cardinality")?;
    let cardinality = match cardinality_value.as_str() {
        Some("many-to-one") => Cardinality::ManyToOne,
        Some("one-to-one") => Cardinality::OneToOne,
        _ => {
            return Err(expected(
                &format!("{path}.cardinality"),
                "\"many-to-one\" or \"one-to-one\"",
                cardinality_value,
            ));
        }
    };

    let signals_path = format!("{path}.signals");
    let signals = object(required(fields, path, "signals")?, &signals_path)?;
    Ok(OverrideRelationship {
        from,
        to,
        confidence,
        cardinality,
        signals: Signals {
            value_overlap: number(signals, &signals_path, "valueOverlap")?,
            name_similarity: number(signals, &signals_path, "nameSimilarity")?,
            type_match: number(signals, &signals_path, "typeMatch")?,
            cardinality_shape: number(signals, &signals_path, "cardinalityShape")?,
        },
    })
}

/// Parses semantic-model.json; see the module documentation.
pub fn parse_semantic_model_file(text: &str) -> Result<SemanticModelFile> {
    let value = document(text)?;
    let fields = top_level(&value)?;
    let generated_at = timestamp(fields, "$", "generatedAt")?;
    let mut entities = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (index, value) in array(fields, "$", "entities")?.iter().enumerate() {
        let path = format!("$.entities[{index}]");
        let entity = parse_entity(value, &path)?;
        if let Some(first) = seen.insert(entity.name.clone(), index) {
            return Err(Error::config(
                format!("{path}.name"),
                format!(
                    "the entity name `{}` is already used by $.entities[{first}]",
                    entity.name
                ),
            ));
        }
        entities.push(entity);
    }
    Ok(SemanticModelFile {
        generated_at,
        model: SemanticModel { entities },
    })
}

fn parse_entity(value: &Value, path: &str) -> Result<SemanticEntity> {
    let fields = item(value, path)?;
    let dimensions = array(fields, path, "dimensions")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_dimension(value, &format!("{path}.dimensions[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    let measures = array(fields, path, "measures")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_measure(value, &format!("{path}.measures[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    Ok(SemanticEntity {
        name: string(fields, path, "name")?,
        table: string(fields, path, "table")?,
        description: optional_string(fields, path, "description")?,
        synonyms: strings(fields, path, "synonyms")?,
        dimensions,
        measures,
        belongs_to: strings(fields, path, "belongsTo")?,
        has_many: strings(fields, path, "hasMany")?,
        has_one: strings(fields, path, "hasOne")?,
    })
}

fn parse_dimension(value: &Value, path: &str) -> Result<SemanticDimension> {
    let fields = item(value, path)?;
    let kind_value = required(fields, path, "kind")?;
    let kind = match kind_value.as_str() {
        Some("categorical") => DimensionKind::Categorical,
        Some("time") => DimensionKind::Time,
        _ => {
            return Err(expected(
                &format!("{path}.kind"),
                "\"categorical\" or \"time\"",
                kind_value,
            ));
        }
    };
    let grain = match fields.get("grain") {
        None => None,
        Some(value) if value.as_str() == Some("day") => Some(TimeGrain::Day),
        Some(value) => return Err(expected(&format!("{path}.grain"), "\"day\"", value)),
    };
    Ok(SemanticDimension {
        name: string(fields, path, "name")?,
        column: string(fields, path, "column")?,
        kind,
        grain,
        values: optional_strings(fields, path, "values")?,
        description: optional_string(fields, path, "description")?,
        synonyms: optional_strings(fields, path, "synonyms")?,
    })
}

fn parse_measure(value: &Value, path: &str) -> Result<SemanticMeasure> {
    let fields = item(value, path)?;
    let agg_value = required(fields, path, "agg")?;
    let agg = match agg_value.as_str() {
        Some("count") => Aggregation::Count,
        Some("sum") => Aggregation::Sum,
        _ => {
            return Err(expected(
                &format!("{path}.agg"),
                "\"count\" or \"sum\"",
                agg_value,
            ));
        }
    };
    Ok(SemanticMeasure {
        name: string(fields, path, "name")?,
        agg,
        column: optional_string(fields, path, "column")?,
        grain: string(fields, path, "grain")?,
        description: optional_string(fields, path, "description")?,
        synonyms: optional_strings(fields, path, "synonyms")?,
    })
}

/// Parses verdicts.json: a top-level version key is refused as for every
/// file, and the rest is read by [`parse_verdicts`].
pub fn parse_verdicts_file(text: &str) -> Result<ParsedVerdicts> {
    let value = document(text)?;
    if let Value::Object(fields) = &value {
        refuse_version(fields)?;
    }
    parse_verdicts(text)
}

/// Parses glossary.json; see the module documentation.
pub fn parse_glossary_file(text: &str) -> Result<GlossaryFile> {
    let value = document(text)?;
    let fields = top_level(&value)?;
    let generated_at = match fields.get("generatedAt") {
        None => None,
        Some(_) => Some(timestamp(fields, "$", "generatedAt")?),
    };
    let entries = array(fields, "$", "entries")?
        .iter()
        .enumerate()
        .map(|(index, value)| parse_entry(value, &format!("$.entries[{index}]")))
        .collect::<Result<Vec<_>>>()?;
    Ok(GlossaryFile {
        generated_at,
        entries,
    })
}

fn parse_entry(value: &Value, path: &str) -> Result<GlossaryEntry> {
    let fields = item(value, path)?;
    let term = string(fields, path, "term")?.trim().to_owned();
    if term.is_empty() {
        return Err(Error::config(
            format!("{path}.term"),
            "expected a non-blank string, found a blank one",
        ));
    }
    let maps_to = match fields.get("mapsTo") {
        None => None,
        Some(value) => {
            let path = format!("{path}.mapsTo");
            let fields = object(value, &path)?;
            Some(GlossaryMapping {
                table: string(fields, &path, "table")?,
                column: optional_string(fields, &path, "column")?,
            })
        }
    };
    let confidence = match fields.get("confidence") {
        None => GLOSSARY_CONFIDENCE_FLOOR,
        Some(_) => number(fields, path, "confidence")?,
    };
    Ok(GlossaryEntry {
        term,
        definition: optional_string(fields, path, "definition")?
            .map(|definition| definition.trim().to_owned())
            .unwrap_or_default(),
        synonyms: optional_strings(fields, path, "synonyms")?.unwrap_or_default(),
        maps_to,
        confidence,
        source: optional_string(fields, path, "source")?,
    })
}

/// The import of `files` for `source`; see the module documentation.
///
/// A reference from one file to what another file does not hold, and a
/// verdict key that is not `from_table.from_column->to_table.to_column`, are
/// refused with the referencing file and its JSON path.
pub fn build_import(source: &SourceId, files: &DatactxFiles) -> Result<DatactxImport, FileError> {
    let schema = SchemaId::new(source.clone(), IMPORT_SCHEMA);
    let schema_from = imported_from(SCHEMA, Some(files.schema.generated_at));
    let relationships_from = imported_from(RELATIONSHIPS, Some(files.relationships.generated_at));
    let verdicts_from = imported_from(VERDICTS, None);
    let model_from = imported_from(SEMANTIC_MODEL, Some(files.semantic_model.generated_at));
    let observed_at = time(files.schema.generated_at);

    let tables: HashMap<&str, (TableId, HashSet<&str>)> = files
        .schema
        .tables
        .iter()
        .map(|table| {
            (
                table.name.as_str(),
                (
                    schema.table(table.name.as_str()),
                    table
                        .columns
                        .iter()
                        .map(|column| column.name.as_str())
                        .collect(),
                ),
            )
        })
        .collect();

    let mut builder = Builder::default();
    let source_id = NodeId::source(source);
    builder.node(with_import(
        Node::new(source_id.clone(), Status::Declared)
            .with_properties(json!({ "name": source.as_str() })),
        &schema_from,
    ));
    for table in &files.schema.tables {
        let id = schema.table(table.name.as_str());
        let profile = TableProfile {
            table: id.clone(),
            row_count: table.row_count,
            row_count_exactness: Exactness::Exact,
            sample_size: None,
            sampling: None,
            column_count: table.column_count,
            columns: Vec::new(),
        };
        let table_id = NodeId::table(&id);
        builder.node(with_import(table_node(&id, Some(&profile)), &schema_from));
        builder.edge(EdgeKind::Contains, &source_id, &table_id, Status::Declared);
        for column in &table.columns {
            let node = with_import(schema_column_node(&id, column), &schema_from);
            builder.edge(EdgeKind::HasColumn, &table_id, &node.id, Status::Declared);
            builder.node(node);
        }
    }

    let endpoint = |raw: &OverrideEndpoint, file: &'static str, path: &str| {
        let Some((table, columns)) = tables.get(raw.table.as_str()) else {
            return Err(FileError::new(
                file,
                Error::config(
                    format!("{path}.table"),
                    format!("no table of {SCHEMA} is named `{}`", raw.table),
                ),
            ));
        };
        if !columns.contains(raw.column.as_str()) {
            return Err(FileError::new(
                file,
                Error::config(
                    format!("{path}.column"),
                    format!(
                        "the table `{}` of {SCHEMA} has no column `{}`",
                        raw.table, raw.column
                    ),
                ),
            ));
        }
        Ok(Endpoint {
            table: table.clone(),
            column: raw.column.clone(),
        })
    };
    let mut relationship = |raw: &OverrideRelationship,
                            file: &'static str,
                            path: &str,
                            provenance: Provenance,
                            observed_at: SystemTime,
                            from: &Value|
     -> Result<(), FileError> {
        let relationship = Relationship {
            from: endpoint(&raw.from, file, &format!("{path}.from"))?,
            to: endpoint(&raw.to, file, &format!("{path}.to"))?,
            confidence: raw.confidence,
            cardinality: raw.cardinality,
            signals: raw.signals,
            kind: RelationshipKind::Inferred,
            provenance,
            observed_at,
        };
        let node = with_import(
            Node::relationship(&relationship).map_err(|error| FileError::new(file, error))?,
            from,
        );
        let from_column =
            NodeId::column(&relationship.from.table.column(&relationship.from.column));
        let to_column = NodeId::column(&relationship.to.table.column(&relationship.to.column));
        builder.edge(EdgeKind::FromColumn, &node.id, &from_column, node.status);
        builder.edge(EdgeKind::ToColumn, &node.id, &to_column, node.status);
        builder.node(node);
        Ok(())
    };
    for (index, raw) in files.relationships.relationships.iter().enumerate() {
        relationship(
            raw,
            RELATIONSHIPS,
            &format!("$.relationships[{index}]"),
            Provenance::Inference,
            time(files.relationships.generated_at),
            &relationships_from,
        )?;
    }
    let verdicts = files
        .verdicts
        .as_ref()
        .map(|verdicts| verdicts.verdicts.clone())
        .unwrap_or_default();
    for (index, raw) in files
        .verdicts
        .iter()
        .flat_map(|verdicts| verdicts.overrides.iter())
        .enumerate()
    {
        if verdicts.get(&raw.key()) == Some(&Verdict::Rejected) {
            continue;
        }
        relationship(
            raw,
            VERDICTS,
            &format!("$.overrides[{index}]"),
            Provenance::Override,
            observed_at,
            &verdicts_from,
        )?;
    }
    for key in verdicts.keys() {
        if keyed_relationship(source, key).is_none() {
            return Err(FileError::new(
                VERDICTS,
                Error::config(
                    format!("$.verdicts[{}]", Value::String(key.clone())),
                    "the key is not of the form from_table.from_column->to_table.to_column",
                ),
            ));
        }
    }

    let model = &files.semantic_model.model;
    let names: HashSet<&str> = model
        .entities
        .iter()
        .map(|entity| entity.name.as_str())
        .collect();
    let model_error = |path: String, message: String| {
        FileError::new(SEMANTIC_MODEL, Error::config(path, message))
    };
    for (index, entity) in model.entities.iter().enumerate() {
        let path = format!("$.entities[{index}]");
        let Some((table, columns)) = tables.get(entity.table.as_str()) else {
            return Err(model_error(
                format!("{path}.table"),
                format!("no table of {SCHEMA} is named `{}`", entity.table),
            ));
        };
        let column = |member: &str, column: &str| {
            if columns.contains(column) {
                Ok(())
            } else {
                Err(model_error(
                    format!("{path}.{member}.column"),
                    format!(
                        "the table `{}` of {SCHEMA} has no column `{column}`",
                        entity.table
                    ),
                ))
            }
        };
        for (index, dimension) in entity.dimensions.iter().enumerate() {
            column(&format!("dimensions[{index}]"), &dimension.column)?;
        }
        for (index, measure) in entity.measures.iter().enumerate() {
            if let Some(name) = &measure.column {
                column(&format!("measures[{index}]"), name)?;
            }
        }
        for (key, names_of) in [
            ("belongsTo", &entity.belongs_to),
            ("hasMany", &entity.has_many),
            ("hasOne", &entity.has_one),
        ] {
            for (index, name) in names_of.iter().enumerate() {
                if !names.contains(name.as_str()) {
                    return Err(model_error(
                        format!("{path}.{key}[{index}]"),
                        format!("no entity of the model is named `{name}`"),
                    ));
                }
            }
        }

        let entity_id = NodeId::entity(source, &entity.name);
        builder.node(with_import(
            entity_node(entity_id.clone(), entity),
            &model_from,
        ));
        builder.edge(
            EdgeKind::DescribesTable,
            &entity_id,
            &NodeId::table(table),
            Status::Inferred,
        );
        for dimension in &entity.dimensions {
            let id = NodeId::dimension(source, &entity.name, &dimension.name);
            builder.node(with_import(
                dimension_node(id.clone(), &entity.name, dimension),
                &model_from,
            ));
            builder.edge(EdgeKind::HasDimension, &entity_id, &id, Status::Inferred);
        }
        for measure in &entity.measures {
            let id = NodeId::measure(source, &entity.name, &measure.name);
            builder.node(with_import(
                measure_node(id.clone(), &entity.name, measure),
                &model_from,
            ));
            builder.edge(EdgeKind::HasMeasure, &entity_id, &id, Status::Inferred);
        }
    }
    for entity in &model.entities {
        let entity_id = NodeId::entity(source, &entity.name);
        for (kind, names) in [
            (EdgeKind::BelongsTo, &entity.belongs_to),
            (EdgeKind::HasMany, &entity.has_many),
            (EdgeKind::HasOne, &entity.has_one),
        ] {
            for name in names {
                builder.edge(
                    kind,
                    &entity_id,
                    &NodeId::entity(source, name),
                    Status::Inferred,
                );
            }
        }
    }

    // An edge comes from the file of the node it starts at.
    let origins: HashMap<&NodeId, &Value> = builder
        .nodes
        .iter()
        .filter_map(|node| Some((&node.id, node.properties.get("importedFrom")?)))
        .collect();
    let edges = builder
        .edges
        .iter()
        .map(|edge| {
            let mut edge = edge.clone();
            if let Some(from) = origins.get(&edge.from) {
                edge.properties = json!({ "importedFrom": from });
            }
            edge
        })
        .collect();
    Ok(DatactxImport {
        snapshot: RunSnapshot {
            source: source.clone(),
            observed_at,
            nodes: builder.nodes,
            edges,
            conflict_candidates: Vec::new(),
        },
        verdicts,
        glossary: files.glossary.clone(),
    })
}

/// The column node of `column` of `table`, observed, with its profile in the
/// shape a recording run writes and `distinctCount` `null` when the file
/// has it so.
fn schema_column_node(table: &TableId, column: &SchemaColumn) -> Node {
    let profile = ColumnProfile {
        name: column.name.clone(),
        declared_type: Some(column.declared_type.clone()),
        kind: column.kind,
        null_count: column.null_count,
        null_percent: column.null_percent,
        distinct_count: column.distinct_count.unwrap_or_default(),
        min: column.min.clone(),
        max: column.max.clone(),
        avg: column.avg,
        top_values: column.top_values.clone(),
        exactness: ColumnExactness::all(Exactness::Exact),
    };
    let mut node = column_node(
        table,
        &column.name,
        Some(&column.declared_type),
        None,
        Some(&profile),
    );
    if column.distinct_count.is_none()
        && let Some(facts) = node
            .properties
            .get_mut("profile")
            .and_then(Value::as_object_mut)
    {
        facts.insert("distinctCount".into(), Value::Null);
    }
    node
}

/// The relationship node of `key`, `from_table.from_column->to_table.to_column`
/// in the schema [`IMPORT_SCHEMA`] of `source`, for a verdict on a key that
/// names no relationship of the graph: inferred, with no confidence,
/// cardinality or signals, and the properties `key`, `from`, `to`, `kind`
/// (`inferred`) and `importedFrom` (verdicts.json).
///
/// The key is split once at `->`, and each side at its first `.`; `None`
/// when a part is missing or empty.
pub fn keyed_relationship(source: &SourceId, key: &str) -> Option<Node> {
    let (from, to) = key.split_once("->")?;
    let (from_table, from_column) = key_side(from)?;
    let (to_table, to_column) = key_side(to)?;
    let schema = SchemaId::new(source.clone(), IMPORT_SCHEMA);
    let id = NodeId::relationship(
        &schema.table(from_table).column(from_column),
        &schema.table(to_table).column(to_column),
    );
    Some(Node::new(id, Status::Inferred).with_properties(json!({
        "key": key,
        "from": {"schema": IMPORT_SCHEMA, "table": from_table, "column": from_column},
        "to": {"schema": IMPORT_SCHEMA, "table": to_table, "column": to_column},
        "kind": RelationshipKind::Inferred.as_str(),
        "importedFrom": imported_from(VERDICTS, None),
    })))
}

/// The table and the column of one side of a key, split at its first `.`,
/// `None` when either is empty.
fn key_side(text: &str) -> Option<(&str, &str)> {
    let (table, column) = text.split_once('.')?;
    (!table.is_empty() && !column.is_empty()).then_some((table, column))
}

/// The `importedFrom` property: the file and its `generatedAt`, `null` when
/// it has none.
pub fn imported_from(file: &str, generated_at: Option<u64>) -> Value {
    json!({ "file": file, "generatedAt": generated_at })
}

/// `node` with the property `importedFrom` set to `from`.
pub(crate) fn with_import(mut node: Node, from: &Value) -> Node {
    if let Value::Object(properties) = &mut node.properties {
        properties.insert("importedFrom".into(), from.clone());
    }
    node
}

/// The time `millis` Unix milliseconds stand for.
fn time(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

type Fields = Map<String, Value>;

fn document(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| Error::config("$", format!("invalid JSON: {error}")))
}

/// The fields of the top-level object, refused when it declares a version.
fn top_level(value: &Value) -> Result<&Fields> {
    let fields = object(value, "$")?;
    refuse_version(fields)?;
    Ok(fields)
}

/// Refuses a top-level key that declares a version.
fn refuse_version(fields: &Fields) -> Result<()> {
    match VERSION_KEYS
        .iter()
        .find_map(|key| Some((key, fields.get(*key)?)))
    {
        Some((key, found)) => Err(Error::config(
            format!("$.{key}"),
            format!(
                "unsupported version {found}: the .datactx format has no version, \
                 so this build reads only files that declare none"
            ),
        )),
        None => Ok(()),
    }
}

/// The fields of the item at `path`, refused when it claims a decision.
fn item<'a>(value: &'a Value, path: &str) -> Result<&'a Fields> {
    let fields = object(value, path)?;
    if let Some(key) = CLAIM_KEYS.iter().find(|key| fields.contains_key(**key)) {
        return Err(Error::config(
            format!("{path}.{key}"),
            "an approval claim: only verdicts.json records decisions, \
             so no other file may state a status, a decision or a verdict",
        ));
    }
    Ok(fields)
}

fn object<'a>(value: &'a Value, path: &str) -> Result<&'a Fields> {
    value
        .as_object()
        .ok_or_else(|| expected(path, "an object", value))
}

fn required<'a>(fields: &'a Fields, path: &str, name: &str) -> Result<&'a Value> {
    fields
        .get(name)
        .ok_or_else(|| Error::config(path, format!("missing required key \"{name}\"")))
}

fn array<'a>(fields: &'a Fields, path: &str, name: &str) -> Result<&'a [Value]> {
    let value = required(fields, path, name)?;
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| expected(&format!("{path}.{name}"), "an array", value))
}

fn string(fields: &Fields, path: &str, name: &str) -> Result<String> {
    let value = required(fields, path, name)?;
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| expected(&format!("{path}.{name}"), "a string", value))
}

fn optional_string(fields: &Fields, path: &str, name: &str) -> Result<Option<String>> {
    match fields.get(name) {
        None => Ok(None),
        Some(_) => string(fields, path, name).map(Some),
    }
}

fn strings(fields: &Fields, path: &str, name: &str) -> Result<Vec<String>> {
    array(fields, path, name)?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| expected(&format!("{path}.{name}[{index}]"), "a string", value))
        })
        .collect()
}

fn optional_strings(fields: &Fields, path: &str, name: &str) -> Result<Option<Vec<String>>> {
    match fields.get(name) {
        None => Ok(None),
        Some(_) => strings(fields, path, name).map(Some),
    }
}

fn count(fields: &Fields, path: &str, name: &str) -> Result<u64> {
    let value = required(fields, path, name)?;
    value
        .as_u64()
        .ok_or_else(|| expected(&format!("{path}.{name}"), "a non-negative integer", value))
}

fn number(fields: &Fields, path: &str, name: &str) -> Result<f64> {
    let value = required(fields, path, name)?;
    value
        .as_f64()
        .ok_or_else(|| expected(&format!("{path}.{name}"), "a number", value))
}

/// A `generatedAt`: a non-negative integer of Unix milliseconds that a graph
/// file can hold.
fn timestamp(fields: &Fields, path: &str, name: &str) -> Result<u64> {
    let value = required(fields, path, name)?;
    value
        .as_u64()
        .filter(|millis| i64::try_from(*millis).is_ok())
        .ok_or_else(|| {
            expected(
                &format!("{path}.{name}"),
                "a non-negative integer of Unix milliseconds",
                value,
            )
        })
}

fn expected(path: &str, what: &str, found: &Value) -> Error {
    Error::config(path, format!("expected {what}, found {}", describe(found)))
}

fn describe(value: &Value) -> String {
    match value {
        Value::Array(_) => "an array".to_owned(),
        Value::Object(_) => "an object".to_owned(),
        scalar => scalar.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::model::{GraphView, NodeKind};

    const GLOSSARY_HARD: &str = include_str!("../../../../evals/glossary-hard.json");

    /// A parser of one file, its result dropped.
    type Parser = fn(&str) -> Result<()>;

    fn schema_json() -> Value {
        json!({
            "generatedAt": 1_000,
            "tables": [
                {
                    "tableName": "users", "rowCount": 3, "columnCount": 3, "generatedAt": 1_000,
                    "columns": [
                        {"name": "id", "type": "BIGINT", "kind": "numeric", "nullCount": 0,
                         "nullPercent": 0, "distinctCount": 3, "min": 1, "max": 3, "avg": 2.0,
                         "topValues": []},
                        {"name": "name", "type": "VARCHAR", "kind": "text", "nullCount": 1,
                         "nullPercent": 33.3, "distinctCount": null, "min": null, "max": null,
                         "avg": null, "topValues": [{"value": "ann", "count": 1}]},
                        {"name": "signup", "type": "DATE", "kind": "date", "nullCount": 0,
                         "nullPercent": 0, "distinctCount": 3, "min": "2025-01-01",
                         "max": "2025-03-01", "avg": null, "topValues": []}
                    ]
                },
                {
                    "tableName": "orders", "rowCount": 4, "columnCount": 4,
                    "columns": [
                        {"name": "id", "type": "BIGINT", "kind": "numeric", "nullCount": 0,
                         "nullPercent": 0, "distinctCount": 4, "min": 1, "max": 4, "avg": 2.5,
                         "topValues": []},
                        {"name": "user_id", "type": "BIGINT", "kind": "numeric", "nullCount": 0,
                         "nullPercent": 0, "distinctCount": 3, "min": 1, "max": 3, "avg": 1.5,
                         "topValues": []},
                        {"name": "amount", "type": "DOUBLE", "kind": "numeric", "nullCount": 0,
                         "nullPercent": 0, "distinctCount": 4, "min": 0.5, "max": 9.25,
                         "avg": 4.0, "topValues": []},
                        {"name": "status", "type": "VARCHAR", "kind": "text", "nullCount": 0,
                         "nullPercent": 0, "distinctCount": 2, "min": null, "max": null,
                         "avg": null, "topValues": [{"value": "paid", "count": 3}]}
                    ]
                }
            ]
        })
    }

    fn relationship_json(from: (&str, &str), to: (&str, &str), confidence: u32) -> Value {
        json!({
            "from": {"table": from.0, "column": from.1},
            "to": {"table": to.0, "column": to.1},
            "confidence": confidence,
            "cardinality": "many-to-one",
            "signals": {"valueOverlap": 1, "nameSimilarity": 0.8, "typeMatch": 1,
                        "cardinalityShape": 1}
        })
    }

    fn relationships_json() -> Value {
        json!({
            "generatedAt": 2_000,
            "relationships": [relationship_json(("orders", "user_id"), ("users", "id"), 95)]
        })
    }

    fn model_json() -> Value {
        json!({
            "generatedAt": 3_000,
            "entities": [
                {
                    "name": "User", "table": "users", "synonyms": ["users", "user"],
                    "dimensions": [
                        {"name": "signup", "column": "signup", "kind": "time", "grain": "day"}
                    ],
                    "measures": [{"name": "users_count", "agg": "count", "grain": "users"}],
                    "belongsTo": [], "hasMany": ["Order"], "hasOne": []
                },
                {
                    "name": "Order", "table": "orders", "synonyms": ["orders"],
                    "description": "A sale",
                    "dimensions": [
                        {"name": "status", "column": "status", "kind": "categorical",
                         "values": ["paid"], "synonyms": ["state"]}
                    ],
                    "measures": [
                        {"name": "orders_count", "agg": "count", "grain": "orders"},
                        {"name": "sum_amount", "agg": "sum", "column": "amount",
                         "grain": "orders", "description": "Money"}
                    ],
                    "belongsTo": ["User"], "hasMany": [], "hasOne": []
                }
            ]
        })
    }

    fn source() -> SourceId {
        SourceId::new("shop")
    }

    fn files(verdicts: Option<Value>, glossary: Option<Value>) -> DatactxFiles {
        let verdicts = verdicts.map(|value| value.to_string());
        let glossary = glossary.map(|value| value.to_string());
        let (schema, relationships, model) = (
            schema_json().to_string(),
            relationships_json().to_string(),
            model_json().to_string(),
        );
        parse_files(&DatactxTexts {
            schema: &schema,
            relationships: &relationships,
            semantic_model: &model,
            verdicts: verdicts.as_deref(),
            glossary: glossary.as_deref(),
        })
        .unwrap()
    }

    /// The field of the [`Error::Config`] of `result`.
    fn field<T: fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Config { field, .. }) => field,
            other => panic!("{other:?}"),
        }
    }

    /// `value` with the JSON pointer `pointer` set to `to`, or removed when
    /// `to` is `None`.
    fn edit(mut value: Value, pointer: &str, to: Option<Value>) -> String {
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        let parent = value.pointer_mut(parent).unwrap();
        match (parent, to) {
            (Value::Object(fields), Some(to)) => {
                fields.insert(key.to_owned(), to);
            }
            (Value::Object(fields), None) => {
                fields.remove(key);
            }
            (Value::Array(items), Some(to)) => items[key.parse::<usize>().unwrap()] = to,
            (other, _) => panic!("{other}"),
        }
        value.to_string()
    }

    #[test]
    fn schema_json_parses_with_the_oracle_shape() {
        let schema = parse_schema_file(&schema_json().to_string()).unwrap();
        assert_eq!(schema.generated_at, 1_000);
        assert_eq!(schema.tables.len(), 2);
        let users = &schema.tables[0];
        assert_eq!((users.name.as_str(), users.row_count), ("users", 3));
        assert_eq!(users.column_count, 3);
        let name = &users.columns[1];
        assert_eq!(name.kind, ColumnKind::Text);
        assert_eq!(name.distinct_count, None);
        assert_eq!(name.top_values[0].value, "ann");
        assert_eq!(users.columns[0].min, Some(Scalar::Integer(1)));
        assert_eq!(
            users.columns[2].min,
            Some(Scalar::Text("2025-01-01".into()))
        );
        assert_eq!(schema.tables[1].columns[2].max, Some(Scalar::Float(9.25)));
        assert_eq!(schema.tables[1].columns[2].avg, Some(4.0));

        // An unknown key is ignored.
        let extra = edit(schema_json(), "/tables/0/note", Some(json!("x")));
        assert!(parse_schema_file(&extra).is_ok());
    }

    #[test]
    fn schema_json_refuses_a_wrong_shape_with_its_path() {
        let cases = [
            ("{".to_owned(), "$"),
            ("[]".to_owned(), "$"),
            (edit(schema_json(), "/generatedAt", None), "$"),
            (
                edit(schema_json(), "/generatedAt", Some(json!(-1))),
                "$.generatedAt",
            ),
            (
                edit(schema_json(), "/generatedAt", Some(json!(1.5))),
                "$.generatedAt",
            ),
            (
                edit(schema_json(), "/generatedAt", Some(json!(u64::MAX))),
                "$.generatedAt",
            ),
            (edit(schema_json(), "/tables", Some(json!({}))), "$.tables"),
            (
                edit(schema_json(), "/tables/1", Some(json!(1))),
                "$.tables[1]",
            ),
            (
                edit(schema_json(), "/tables/0/tableName", Some(json!(1))),
                "$.tables[0].tableName",
            ),
            (
                edit(schema_json(), "/tables/0/rowCount", Some(json!(-3))),
                "$.tables[0].rowCount",
            ),
            (
                edit(schema_json(), "/tables/0/columns", None),
                "$.tables[0]",
            ),
            (
                edit(
                    schema_json(),
                    "/tables/0/columns/0/kind",
                    Some(json!("integer")),
                ),
                "$.tables[0].columns[0].kind",
            ),
            (
                edit(
                    schema_json(),
                    "/tables/0/columns/0/distinctCount",
                    Some(json!("3")),
                ),
                "$.tables[0].columns[0].distinctCount",
            ),
            (
                edit(schema_json(), "/tables/0/columns/0/distinctCount", None),
                "$.tables[0].columns[0]",
            ),
            (
                edit(schema_json(), "/tables/0/columns/0/min", Some(json!([1]))),
                "$.tables[0].columns[0].min",
            ),
            (
                edit(schema_json(), "/tables/0/columns/0/avg", Some(json!("2"))),
                "$.tables[0].columns[0].avg",
            ),
            (
                edit(
                    schema_json(),
                    "/tables/0/columns/0/nullPercent",
                    Some(json!(null)),
                ),
                "$.tables[0].columns[0].nullPercent",
            ),
            (
                edit(
                    schema_json(),
                    "/tables/0/columns/1/topValues/0",
                    Some(json!({"value": 1, "count": 1})),
                ),
                "$.tables[0].columns[1].topValues[0].value",
            ),
            (
                edit(schema_json(), "/tables/1/tableName", Some(json!("users"))),
                "$.tables[1].tableName",
            ),
        ];
        for (text, path) in cases {
            assert_eq!(field(parse_schema_file(&text)), path, "{text}");
        }
    }

    #[test]
    fn a_version_field_is_refused_in_every_file() {
        let documents = [
            schema_json(),
            relationships_json(),
            model_json(),
            json!({"verdicts": {}}),
            json!({"entries": []}),
        ];
        for key in VERSION_KEYS {
            for document in &documents {
                let text = edit(document.clone(), &format!("/{key}"), Some(json!(2)));
                let parsers: [Parser; 5] = [
                    |text| parse_schema_file(text).map(drop),
                    |text| parse_relationships_file(text).map(drop),
                    |text| parse_semantic_model_file(text).map(drop),
                    |text| parse_verdicts_file(text).map(drop),
                    |text| parse_glossary_file(text).map(drop),
                ];
                let index = documents
                    .iter()
                    .position(|other| other == document)
                    .unwrap();
                match parsers[index](&text) {
                    Err(Error::Config { field, message }) => {
                        assert_eq!(field, format!("$.{key}"));
                        assert!(message.contains("unsupported version 2"), "{message}");
                    }
                    other => panic!("{key} {index}: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn an_approval_claim_is_refused_on_every_item_of_the_four_files() {
        for claim in CLAIM_KEYS {
            let cases: [(String, Parser, String); 9] = [
                (
                    edit(
                        schema_json(),
                        &format!("/tables/0/{claim}"),
                        Some(json!("approved")),
                    ),
                    |text| parse_schema_file(text).map(drop),
                    format!("$.tables[0].{claim}"),
                ),
                (
                    edit(
                        schema_json(),
                        &format!("/tables/1/columns/2/{claim}"),
                        Some(json!("accepted")),
                    ),
                    |text| parse_schema_file(text).map(drop),
                    format!("$.tables[1].columns[2].{claim}"),
                ),
                (
                    edit(
                        relationships_json(),
                        &format!("/relationships/0/{claim}"),
                        Some(json!("approved")),
                    ),
                    |text| parse_relationships_file(text).map(drop),
                    format!("$.relationships[0].{claim}"),
                ),
                (
                    edit(
                        model_json(),
                        &format!("/entities/1/{claim}"),
                        Some(json!("accepted")),
                    ),
                    |text| parse_semantic_model_file(text).map(drop),
                    format!("$.entities[1].{claim}"),
                ),
                (
                    edit(
                        model_json(),
                        &format!("/entities/1/dimensions/0/{claim}"),
                        Some(json!("approved")),
                    ),
                    |text| parse_semantic_model_file(text).map(drop),
                    format!("$.entities[1].dimensions[0].{claim}"),
                ),
                (
                    edit(
                        model_json(),
                        &format!("/entities/1/measures/1/{claim}"),
                        Some(json!("approved")),
                    ),
                    |text| parse_semantic_model_file(text).map(drop),
                    format!("$.entities[1].measures[1].{claim}"),
                ),
                (
                    edit(
                        json!({"entries": [{"term": "a"}, {"term": "b"}]}),
                        &format!("/entries/1/{claim}"),
                        Some(json!("approved")),
                    ),
                    |text| parse_glossary_file(text).map(drop),
                    format!("$.entries[1].{claim}"),
                ),
                (
                    edit(
                        relationships_json(),
                        &format!("/relationships/0/{claim}"),
                        Some(json!(null)),
                    ),
                    |text| parse_relationships_file(text).map(drop),
                    format!("$.relationships[0].{claim}"),
                ),
                (
                    edit(
                        json!({"entries": [{"term": "a"}]}),
                        &format!("/entries/0/{claim}"),
                        Some(json!({"verdict": "accepted"})),
                    ),
                    |text| parse_glossary_file(text).map(drop),
                    format!("$.entries[0].{claim}"),
                ),
            ];
            for (text, parse, path) in cases {
                match parse(&text) {
                    Err(Error::Config { field, message }) => {
                        assert_eq!(field, path, "{text}");
                        assert!(message.contains("approval claim"), "{message}");
                    }
                    other => panic!("{text}: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn relationships_json_follows_its_field_rules() {
        let parsed = parse_relationships_file(&relationships_json().to_string()).unwrap();
        assert_eq!(parsed.generated_at, 2_000);
        assert_eq!(parsed.relationships[0].key(), "orders.user_id->users.id");
        assert_eq!(parsed.relationships[0].confidence, 95);
        assert_eq!(parsed.relationships[0].signals.name_similarity, 0.8);
        // The key the oracle does not write, and any other unknown key, are
        // ignored.
        let extra = edit(
            relationships_json(),
            "/relationships/0/key",
            Some(json!("x")),
        );
        assert!(parse_relationships_file(&extra).is_ok());

        let cases = [
            (edit(relationships_json(), "/generatedAt", None), "$"),
            (
                edit(relationships_json(), "/relationships", Some(json!(null))),
                "$.relationships",
            ),
            (
                edit(
                    relationships_json(),
                    "/relationships/0/confidence",
                    Some(json!(101)),
                ),
                "$.relationships[0].confidence",
            ),
            (
                edit(
                    relationships_json(),
                    "/relationships/0/confidence",
                    Some(json!(9.5)),
                ),
                "$.relationships[0].confidence",
            ),
            (
                edit(
                    relationships_json(),
                    "/relationships/0/cardinality",
                    Some(json!("many-to-many")),
                ),
                "$.relationships[0].cardinality",
            ),
            (
                edit(
                    relationships_json(),
                    "/relationships/0/signals/typeMatch",
                    Some(json!("1")),
                ),
                "$.relationships[0].signals.typeMatch",
            ),
            (
                edit(
                    relationships_json(),
                    "/relationships/0/signals/valueOverlap",
                    None,
                ),
                "$.relationships[0].signals",
            ),
            (
                edit(
                    relationships_json(),
                    "/relationships/0/from",
                    Some(json!("orders.user_id")),
                ),
                "$.relationships[0].from",
            ),
            (
                edit(
                    relationships_json(),
                    "/relationships/0/to/column",
                    Some(json!(1)),
                ),
                "$.relationships[0].to.column",
            ),
        ];
        for (text, path) in cases {
            assert_eq!(field(parse_relationships_file(&text)), path, "{text}");
        }
    }

    #[test]
    fn semantic_model_json_follows_its_field_rules() {
        let parsed = parse_semantic_model_file(&model_json().to_string()).unwrap();
        assert_eq!(parsed.generated_at, 3_000);
        let order = &parsed.model.entities[1];
        assert_eq!(order.description.as_deref(), Some("A sale"));
        assert_eq!(order.dimensions[0].synonyms, Some(vec!["state".into()]));
        assert_eq!(order.dimensions[0].grain, None);
        assert_eq!(order.measures[1].column.as_deref(), Some("amount"));
        assert_eq!(
            parsed.model.entities[0].dimensions[0].grain,
            Some(TimeGrain::Day)
        );

        let cases = [
            (
                edit(model_json(), "/entities/0/name", Some(json!(null))),
                "$.entities[0].name",
            ),
            (
                edit(model_json(), "/entities/0/synonyms", Some(json!(["a", 1]))),
                "$.entities[0].synonyms[1]",
            ),
            (
                edit(model_json(), "/entities/0/hasOne", None),
                "$.entities[0]",
            ),
            (
                edit(
                    model_json(),
                    "/entities/0/dimensions/0/kind",
                    Some(json!("numeric")),
                ),
                "$.entities[0].dimensions[0].kind",
            ),
            (
                edit(
                    model_json(),
                    "/entities/0/dimensions/0/grain",
                    Some(json!("month")),
                ),
                "$.entities[0].dimensions[0].grain",
            ),
            (
                edit(
                    model_json(),
                    "/entities/1/dimensions/0/values",
                    Some(json!("paid")),
                ),
                "$.entities[1].dimensions[0].values",
            ),
            (
                edit(
                    model_json(),
                    "/entities/1/measures/1/agg",
                    Some(json!("avg")),
                ),
                "$.entities[1].measures[1].agg",
            ),
            (
                edit(model_json(), "/entities/1/measures/1/grain", None),
                "$.entities[1].measures[1]",
            ),
            (
                edit(model_json(), "/entities/1/name", Some(json!("User"))),
                "$.entities[1].name",
            ),
        ];
        for (text, path) in cases {
            assert_eq!(field(parse_semantic_model_file(&text)), path, "{text}");
        }
    }

    #[test]
    fn verdicts_json_is_read_by_parse_verdicts() {
        let parsed = parse_verdicts_file(
            &json!({"verdicts": {"a.b->c.d": "rejected"}, "overrides": []}).to_string(),
        )
        .unwrap();
        assert_eq!(
            parsed,
            parse_verdicts(r#"{"verdicts": {"a.b->c.d": "rejected"}}"#).unwrap()
        );
        assert_eq!(field(parse_verdicts_file("{\"verdicts\": ")), "$");
        assert_eq!(field(parse_verdicts_file(r#"{"note": 1}"#)), "$");
    }

    #[test]
    fn glossary_json_reads_the_committed_hard_glossary() {
        let glossary = parse_glossary_file(GLOSSARY_HARD).unwrap();
        assert_eq!(glossary.generated_at, Some(0));
        assert_eq!(glossary.entries.len(), 12);
        for entry in &glossary.entries {
            assert_eq!(entry.source.as_deref(), Some("finance-glossary.md"));
        }
        assert_eq!(glossary.entries[0].term, "net revenue");
        assert_eq!(
            glossary.entries[0].maps_to,
            Some(GlossaryMapping {
                table: "inv".into(),
                column: Some("net_amt".into()),
            })
        );
        assert_eq!(glossary.entries[0].confidence, 0.95);
    }

    #[test]
    fn glossary_json_defaults_and_refusals() {
        let parsed =
            parse_glossary_file(r#"{"entries": [{"term": "  Revenue  ", "definition": " in "}]}"#)
                .unwrap();
        assert_eq!(parsed.generated_at, None);
        assert_eq!(
            parsed.entries,
            [GlossaryEntry {
                term: "Revenue".into(),
                definition: "in".into(),
                synonyms: Vec::new(),
                maps_to: None,
                confidence: 0.5,
                source: None,
            }]
        );
        let cases = [
            ("[]", "$"),
            (r#"{"terms": []}"#, "$"),
            (r#"{"entries": {}}"#, "$.entries"),
            (r#"{"generatedAt": -5, "entries": []}"#, "$.generatedAt"),
            (r#"{"entries": ["Revenue"]}"#, "$.entries[0]"),
            (r#"{"entries": [{"definition": "x"}]}"#, "$.entries[0]"),
            (r#"{"entries": [{"term": "  "}]}"#, "$.entries[0].term"),
            (r#"{"entries": [{"term": 1}]}"#, "$.entries[0].term"),
            (
                r#"{"entries": [{"term": "a", "definition": 1}]}"#,
                "$.entries[0].definition",
            ),
            (
                r#"{"entries": [{"term": "a", "synonyms": ["x", 2]}]}"#,
                "$.entries[0].synonyms[1]",
            ),
            (
                r#"{"entries": [{"term": "a", "synonyms": "x"}]}"#,
                "$.entries[0].synonyms",
            ),
            (
                r#"{"entries": [{"term": "a", "confidence": "high"}]}"#,
                "$.entries[0].confidence",
            ),
            (
                r#"{"entries": [{"term": "a", "confidence": null}]}"#,
                "$.entries[0].confidence",
            ),
            (
                r#"{"entries": [{"term": "a", "mapsTo": {"column": "x"}}]}"#,
                "$.entries[0].mapsTo",
            ),
            (
                r#"{"entries": [{"term": "a", "mapsTo": {"table": "t", "column": 1}}]}"#,
                "$.entries[0].mapsTo.column",
            ),
            (
                r#"{"entries": [{"term": "a", "source": ["x"]}]}"#,
                "$.entries[0].source",
            ),
        ];
        for (text, path) in cases {
            assert_eq!(field(parse_glossary_file(text)), path, "{text}");
        }
    }

    #[test]
    fn parse_files_names_the_file_at_fault() {
        let (schema, relationships, model) = (
            schema_json().to_string(),
            relationships_json().to_string(),
            model_json().to_string(),
        );
        let texts = DatactxTexts {
            schema: &schema,
            relationships: &relationships,
            semantic_model: &model,
            verdicts: Some("{}"),
            glossary: Some(r#"{"entries": [{"term": "a"}"#),
        };
        let error = parse_files(&texts).unwrap_err();
        assert_eq!(error.file, GLOSSARY);
        assert!(matches!(&error.error, Error::Config { field, .. } if field == "$"));
        assert!(
            error
                .to_string()
                .starts_with("glossary.json: $: invalid JSON"),
            "{error}"
        );

        let error = parse_files(&DatactxTexts {
            verdicts: Some(r#"{"version": 1}"#),
            ..texts
        })
        .unwrap_err();
        assert_eq!(error.file, VERDICTS);
        assert_eq!(error.to_string().split(": ").nth(1), Some("$.version"));

        let error = parse_files(&DatactxTexts {
            relationships: "",
            ..texts
        })
        .unwrap_err();
        assert_eq!(error.file, RELATIONSHIPS);
    }

    fn node<'a>(import: &'a DatactxImport, id: &NodeId) -> &'a Node {
        import
            .snapshot
            .nodes
            .iter()
            .find(|node| &node.id == id)
            .unwrap_or_else(|| panic!("{id}"))
    }

    fn schema_id() -> SchemaId {
        SchemaId::new(source(), IMPORT_SCHEMA)
    }

    #[test]
    fn the_import_maps_each_file_to_its_kinds_statuses_and_provenance() {
        let import = build_import(&source(), &files(None, None)).unwrap();
        let snapshot = &import.snapshot;
        assert_eq!(snapshot.source, source());
        assert_eq!(snapshot.observed_at, time(1_000));
        assert!(snapshot.conflict_candidates.is_empty());
        assert!(import.verdicts.is_empty());
        assert_eq!(import.glossary, None);

        let users = schema_id().table("users");
        let orders = schema_id().table("orders");
        let expected_status = |kind: NodeKind| match kind {
            NodeKind::Source => Status::Declared,
            NodeKind::Table | NodeKind::Column => Status::Observed,
            _ => Status::Inferred,
        };
        let file_of = |kind: NodeKind| match kind {
            NodeKind::Source | NodeKind::Table | NodeKind::Column => (SCHEMA, 1_000),
            NodeKind::Relationship => (RELATIONSHIPS, 2_000),
            _ => (SEMANTIC_MODEL, 3_000),
        };
        for node in &snapshot.nodes {
            assert_eq!(node.status, expected_status(node.kind), "{}", node.id);
            let (file, generated_at) = file_of(node.kind);
            assert_eq!(
                node.properties["importedFrom"],
                json!({"file": file, "generatedAt": generated_at}),
                "{}",
                node.id
            );
        }
        let kinds: HashSet<NodeKind> = snapshot.nodes.iter().map(|node| node.kind).collect();
        assert_eq!(kinds.len(), 7, "{kinds:?}");
        let ids: HashMap<&NodeId, &Node> =
            snapshot.nodes.iter().map(|node| (&node.id, node)).collect();
        assert_eq!(ids.len(), snapshot.nodes.len());
        for edge in &snapshot.edges {
            let from = ids.get(&edge.from).unwrap_or_else(|| panic!("{}", edge.id));
            assert!(ids.contains_key(&edge.to), "{}", edge.id);
            assert_eq!(
                edge.properties["importedFrom"], from.properties["importedFrom"],
                "{}",
                edge.id
            );
            assert_ne!(edge.status, Status::Approved);
        }

        // The table and column nodes carry the oracle's profile facts.
        let table = node(&import, &NodeId::table(&users));
        assert_eq!(table.properties["name"], json!("users"));
        assert_eq!(table.properties["schema"], json!("main"));
        assert_eq!(
            table.properties["profile"],
            json!({"rowCount": 3, "rowCountExactness": "exact", "sampleSize": null,
                   "columnCount": 3})
        );
        let name = node(&import, &NodeId::column(&users.column("name")));
        assert_eq!(name.properties["declaredType"], json!("VARCHAR"));
        assert_eq!(name.properties["profile"]["distinctCount"], json!(null));
        assert_eq!(name.properties["profile"]["nullPercent"], json!(33.3));
        assert_eq!(
            name.properties["profile"]["topValues"],
            json!([{"value": "ann", "count": 1}])
        );
        let amount = node(&import, &NodeId::column(&orders.column("amount")));
        assert_eq!(amount.properties["profile"]["distinctCount"], json!(4));
        assert_eq!(amount.properties["profile"]["max"], json!(9.25));
        let signup = node(&import, &NodeId::column(&users.column("signup")));
        assert_eq!(signup.properties["profile"]["min"], json!("2025-01-01"));

        // The relationship has the shape a recording run writes.
        let relationship = node(
            &import,
            &NodeId::relationship(&orders.column("user_id"), &users.column("id")),
        );
        let facts = relationship.relationship_facts().unwrap();
        assert_eq!(facts.key, "orders.user_id->users.id");
        assert_eq!(facts.confidence, 95);
        assert_eq!(relationship.properties["kind"], json!("inferred"));
        assert_eq!(
            relationship.properties["provenance"],
            json!({"source": "inference", "constraint": null})
        );
        assert_eq!(relationship.properties["observedAt"], json!(2_000));
        assert_eq!(relationship.properties["from"]["schema"], json!("main"));

        // The model reads back equal to the file's.
        let view = GraphView {
            nodes: snapshot.nodes.clone(),
            edges: snapshot.edges.clone(),
            ..GraphView::default()
        };
        assert_eq!(
            view.semantic_model().unwrap(),
            files(None, None).semantic_model.model
        );
    }

    #[test]
    fn overrides_are_upserted_by_key_and_skipped_when_rejected() {
        let mut edited = relationship_json(("orders", "user_id"), ("users", "id"), 60);
        edited["cardinality"] = json!("one-to-one");
        let verdicts = json!({
            "verdicts": {
                "orders.id->users.id": "rejected",
                "orders.user_id->users.id": "accepted",
                "users.id->orders.id": "rejected"
            },
            "overrides": [
                edited,
                relationship_json(("users", "id"), ("orders", "id"), 70),
                relationship_json(("orders", "status"), ("users", "name"), 55)
            ]
        });
        let import = build_import(&source(), &files(Some(verdicts), None)).unwrap();
        let relationships: Vec<&Node> = import
            .snapshot
            .nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Relationship)
            .collect();
        let keys: Vec<&str> = relationships
            .iter()
            .filter_map(|node| node.relationship_key())
            .collect();
        assert_eq!(
            keys,
            ["orders.user_id->users.id", "orders.status->users.name"]
        );
        // The replaced relationship keeps its position and takes the override.
        let replaced = relationships[0];
        assert_eq!(replaced.confidence, Some(60.0));
        assert_eq!(replaced.properties["cardinality"], json!("one-to-one"));
        assert_eq!(
            replaced.properties["provenance"]["source"],
            json!("override")
        );
        assert_eq!(replaced.status, Status::Inferred);
        assert_eq!(replaced.properties["observedAt"], json!(1_000));
        for node in relationships {
            assert_eq!(
                node.properties["importedFrom"],
                json!({"file": "verdicts.json", "generatedAt": null})
            );
        }
        assert_eq!(
            import
                .verdicts
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "orders.id->users.id",
                "orders.user_id->users.id",
                "users.id->orders.id"
            ]
        );
        assert_eq!(import.verdicts["orders.id->users.id"], Verdict::Rejected);
    }

    #[test]
    fn a_reference_another_file_does_not_hold_names_the_referencing_file() {
        let error_of = |verdicts: Option<Value>, relationships: Value, model: Value| {
            let mut files = files(verdicts, None);
            files.relationships = parse_relationships_file(&relationships.to_string()).unwrap();
            files.semantic_model = parse_semantic_model_file(&model.to_string()).unwrap();
            let error = build_import(&source(), &files).unwrap_err();
            match error.error {
                Error::Config { field, .. } => (error.file, field),
                other => panic!("{other:?}"),
            }
        };
        let cases = [
            (
                None,
                edit(
                    relationships_json(),
                    "/relationships/0/to/table",
                    Some(json!("people")),
                ),
                model_json().to_string(),
                (RELATIONSHIPS, "$.relationships[0].to.table"),
            ),
            (
                None,
                edit(
                    relationships_json(),
                    "/relationships/0/from/column",
                    Some(json!("buyer")),
                ),
                model_json().to_string(),
                (RELATIONSHIPS, "$.relationships[0].from.column"),
            ),
            (
                None,
                relationships_json().to_string(),
                edit(model_json(), "/entities/1/table", Some(json!("sales"))),
                (SEMANTIC_MODEL, "$.entities[1].table"),
            ),
            (
                None,
                relationships_json().to_string(),
                edit(
                    model_json(),
                    "/entities/1/dimensions/0/column",
                    Some(json!("state")),
                ),
                (SEMANTIC_MODEL, "$.entities[1].dimensions[0].column"),
            ),
            (
                None,
                relationships_json().to_string(),
                edit(
                    model_json(),
                    "/entities/1/measures/1/column",
                    Some(json!("total")),
                ),
                (SEMANTIC_MODEL, "$.entities[1].measures[1].column"),
            ),
            (
                None,
                relationships_json().to_string(),
                edit(
                    model_json(),
                    "/entities/1/belongsTo/0",
                    Some(json!("Customer")),
                ),
                (SEMANTIC_MODEL, "$.entities[1].belongsTo[0]"),
            ),
            (
                Some(
                    json!({"overrides": [relationship_json(("orders", "user_id"), ("people", "id"), 70)]}),
                ),
                relationships_json().to_string(),
                model_json().to_string(),
                (VERDICTS, "$.overrides[0].to.table"),
            ),
            (
                Some(json!({"verdicts": {"orders.user_id": "rejected"}})),
                relationships_json().to_string(),
                model_json().to_string(),
                (VERDICTS, "$.verdicts[\"orders.user_id\"]"),
            ),
        ];
        for (verdicts, relationships, model, (file, path)) in cases {
            let found = error_of(
                verdicts,
                serde_json::from_str(&relationships).unwrap(),
                serde_json::from_str(&model).unwrap(),
            );
            assert_eq!(found, (file, path.to_owned()));
        }
    }

    #[test]
    fn the_glossary_is_carried_as_parsed() {
        let glossary: Value = serde_json::from_str(GLOSSARY_HARD).unwrap();
        let import = build_import(&source(), &files(None, Some(glossary))).unwrap();
        let carried = import.glossary.unwrap();
        assert_eq!(carried, parse_glossary_file(GLOSSARY_HARD).unwrap());
        // Glossary terms are written by the store, never into the snapshot.
        assert!(
            import
                .snapshot
                .nodes
                .iter()
                .all(|node| node.kind != NodeKind::GlossaryTerm)
        );
    }

    #[test]
    fn a_keyed_relationship_is_built_from_its_key_alone() {
        let node = keyed_relationship(&source(), "inv_staging.acct_id->acct.id").unwrap();
        let schema = schema_id();
        assert_eq!(
            node.id,
            NodeId::relationship(
                &schema.table("inv_staging").column("acct_id"),
                &schema.table("acct").column("id"),
            )
        );
        assert_eq!(node.status, Status::Inferred);
        assert_eq!(node.confidence, None);
        assert_eq!(
            node.relationship_key(),
            Some("inv_staging.acct_id->acct.id")
        );
        assert_eq!(node.relationship_facts(), None);
        assert_eq!(
            node.properties["from"],
            json!({"schema": "main", "table": "inv_staging", "column": "acct_id"})
        );
        assert_eq!(node.properties["kind"], json!("inferred"));
        assert_eq!(
            node.properties["importedFrom"],
            json!({"file": "verdicts.json", "generatedAt": null})
        );
        // A column name keeps every dot after the first.
        let dotted = keyed_relationship(&source(), "a.b.c->d.e").unwrap();
        assert_eq!(dotted.properties["from"]["column"], json!("b.c"));
        for key in [
            "a.b", "a->b.c", "a.b->c", ".b->c.d", "a.->c.d", "a.b->.d", "a.b->c.",
        ] {
            assert_eq!(keyed_relationship(&source(), key), None, "{key}");
        }
    }
}
