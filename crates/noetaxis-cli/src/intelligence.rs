//! The JSON output of `noetaxis profile` and `noetaxis discover`, and the order
//! of the tables they read; `noetaxis graph` writes its times and documents
//! with the same functions.
//!
//! Each command writes one JSON document, followed by one newline, as ADR 0010
//! fixes it, with the keys of M3 added after the existing ones:
//!
//! ```text
//! profile:  {"tables":[{"tableName":..,"rowCount":..,"columnCount":..,"columns":[{"name":..,"type":..,"kind":..,"nullCount":..,"nullPercent":..,"distinctCount":..,"min":..,"max":..,"avg":..,"topValues":[{"value":..,"count":..}],"exactness":{"nullCount":..,"distinctCount":..,"min":..,"max":..,"avg":..,"topValues":..}}],"rowCountExactness":..,"sampleSize":..}],"observations":[{"schema":..,"table":..,"column":..,"kind":..,"reason":..}]}
//! discover: {"relationships":[{"key":..,"from":{"table":..,"column":..},"to":{"table":..,"column":..},"confidence":..,"cardinality":..,"signals":{"valueOverlap":..,"nameSimilarity":..,"typeMatch":..,"cardinalityShape":..},"kind":..,"provenance":{"source":..,"constraint":..},"observedAt":..}],"observations":[{"schema":..,"table":..,"column":..,"kind":..,"reason":..}]}
//! ```
//!
//! Keys appear in exactly that order, because every object is a struct whose
//! fields serde writes in declaration order.
//! Counts are JSON integers, floats are written by `serde_json` in their shortest
//! round-trip form, and a missing or non-finite value is `null`.
//! Table names are bare, without their schema; an observation names the schema
//! apart.
//!
//! Every exactness is `exact`, `sampled` or `estimated`, and `sampleSize` is
//! the number of rows of the sample a table was profiled on, or `null` when it
//! was read whole.
//! A relationship's `kind` is `declared` or `inferred`, its provenance `source`
//! is `constraint`, `inference` or `override`, with the constraint name, or
//! `null`, in `constraint`, and `observedAt` is the time of the run in Unix
//! milliseconds, the one value that differs between two runs.
//! An observation is a table or column that profiling could not read, or a
//! declared foreign key or table discovery could not report; its `column` is
//! `null` when it is about the whole table, its `kind` is one of
//! `permission-denied`, `column-skipped`, `composite-foreign-key`,
//! `foreign-key-unprofiled` and `ambiguous-table-name`, and it never changes
//! the exit status.

use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use noetaxis_core::intelligence::{
    ColumnExactness, ColumnProfile, Discovery, Observation, ProfileReport, Provenance,
    Relationship, Scalar, TableProfile, TopValue,
};
use noetaxis_core::{SourceConfig, SourceKind, SourceMetadata, TableMetadata};
use serde::Serialize;

/// The view names of the data files among `configs`, in argument order.
///
/// A data file is one view named by its file stem; a database contributes no
/// name, so its tables keep their discovery order.
pub fn file_stems(configs: &[SourceConfig]) -> Vec<String> {
    configs
        .iter()
        .filter(|config| config.kind() == SourceKind::File)
        .filter_map(|config| Path::new(config.location()).file_stem())
        .map(|stem| stem.to_string_lossy().into_owned())
        .collect()
}

/// Every table of `metadata`, the views named in `stems` first in that order,
/// then every other table in discovery order.
pub fn ordered_tables<'a>(
    metadata: &'a SourceMetadata,
    stems: &[String],
) -> Vec<&'a TableMetadata> {
    let mut tables: Vec<&TableMetadata> = metadata.tables().collect();
    tables.sort_by_key(|table| {
        stems
            .iter()
            .position(|stem| stem == table.id.name())
            .unwrap_or(usize::MAX)
    });
    tables
}

/// Writes the profile document of `report`, its profiles and its observations,
/// to `out`, followed by a newline.
pub fn write_profile(out: &mut impl Write, report: &ProfileReport) -> io::Result<()> {
    let document = ProfileDocument {
        tables: report.profiles.iter().map(TableJson::from).collect(),
        observations: report
            .observations
            .iter()
            .map(ObservationJson::from)
            .collect(),
    };
    write_document(out, &document)
}

/// Writes the discover document of `discovery`, its relationships and its
/// observations, to `out`, followed by a newline.
pub fn write_discovery(out: &mut impl Write, discovery: &Discovery) -> io::Result<()> {
    let document = DiscoverDocument {
        relationships: discovery
            .relationships
            .iter()
            .map(RelationshipJson::from)
            .collect(),
        observations: discovery
            .observations
            .iter()
            .map(ObservationJson::from)
            .collect(),
    };
    write_document(out, &document)
}

/// Writes `document` as compact JSON and one newline, then flushes `out`.
pub fn write_document(out: &mut impl Write, document: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *out, document)?;
    out.write_all(b"\n")?;
    out.flush()
}

/// `value` when it is finite, and `None`, written as `null`, otherwise.
fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

/// `time` in milliseconds since the Unix epoch, negative before it, and
/// saturated at the bounds of an `i64`.
pub fn unix_millis(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis())
            .map(|millis| -millis)
            .unwrap_or(i64::MIN),
    }
}

#[derive(Serialize)]
struct ProfileDocument<'a> {
    tables: Vec<TableJson<'a>>,
    observations: Vec<ObservationJson<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TableJson<'a> {
    table_name: &'a str,
    row_count: u64,
    column_count: usize,
    columns: Vec<ColumnJson<'a>>,
    row_count_exactness: &'static str,
    sample_size: Option<u64>,
}

impl<'a> From<&'a TableProfile> for TableJson<'a> {
    fn from(profile: &'a TableProfile) -> Self {
        Self {
            table_name: profile.table.name(),
            row_count: profile.row_count,
            column_count: profile.column_count,
            columns: profile.columns.iter().map(ColumnJson::from).collect(),
            row_count_exactness: profile.row_count_exactness.as_str(),
            sample_size: profile.sample_size,
        }
    }
}

/// A table or column that profiling could not read, or a declared foreign key
/// or table that discovery could not report.
#[derive(Serialize)]
struct ObservationJson<'a> {
    schema: &'a str,
    table: &'a str,
    column: Option<&'a str>,
    kind: &'static str,
    reason: &'a str,
}

impl<'a> From<&'a Observation> for ObservationJson<'a> {
    fn from(observation: &'a Observation) -> Self {
        Self {
            schema: observation.table.schema().name(),
            table: observation.table.name(),
            column: observation.column.as_deref(),
            kind: observation.kind.as_str(),
            reason: &observation.reason,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ColumnJson<'a> {
    name: &'a str,
    #[serde(rename = "type")]
    declared_type: Option<&'a str>,
    kind: &'static str,
    null_count: u64,
    null_percent: Option<f64>,
    distinct_count: u64,
    min: Option<ScalarJson<'a>>,
    max: Option<ScalarJson<'a>>,
    avg: Option<f64>,
    top_values: Vec<TopValueJson<'a>>,
    exactness: ExactnessJson,
}

/// How each statistic of a column was obtained.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExactnessJson {
    null_count: &'static str,
    distinct_count: &'static str,
    min: &'static str,
    max: &'static str,
    avg: &'static str,
    top_values: &'static str,
}

impl From<ColumnExactness> for ExactnessJson {
    fn from(exactness: ColumnExactness) -> Self {
        Self {
            null_count: exactness.null_count.as_str(),
            distinct_count: exactness.distinct_count.as_str(),
            min: exactness.min.as_str(),
            max: exactness.max.as_str(),
            avg: exactness.avg.as_str(),
            top_values: exactness.top_values.as_str(),
        }
    }
}

impl<'a> From<&'a ColumnProfile> for ColumnJson<'a> {
    fn from(column: &'a ColumnProfile) -> Self {
        Self {
            name: &column.name,
            declared_type: column.declared_type.as_deref(),
            kind: column.kind.as_str(),
            null_count: column.null_count,
            null_percent: finite(column.null_percent),
            distinct_count: column.distinct_count,
            min: column.min.as_ref().and_then(ScalarJson::new),
            max: column.max.as_ref().and_then(ScalarJson::new),
            avg: column.avg.and_then(finite),
            top_values: column.top_values.iter().map(TopValueJson::from).collect(),
            exactness: ExactnessJson::from(column.exactness),
        }
    }
}

/// A minimum or maximum: a JSON number for an integer or a float, a JSON string
/// for text.
#[derive(Serialize)]
#[serde(untagged)]
enum ScalarJson<'a> {
    Integer(i128),
    Float(f64),
    Text(&'a str),
}

impl<'a> ScalarJson<'a> {
    /// The JSON form of `scalar`, or `None` for a float that is not finite.
    fn new(scalar: &'a Scalar) -> Option<Self> {
        match scalar {
            Scalar::Integer(value) => Some(Self::Integer(*value)),
            Scalar::Float(value) => finite(*value).map(Self::Float),
            Scalar::Text(value) => Some(Self::Text(value)),
        }
    }
}

#[derive(Serialize)]
struct TopValueJson<'a> {
    value: &'a str,
    count: u64,
}

impl<'a> From<&'a TopValue> for TopValueJson<'a> {
    fn from(top: &'a TopValue) -> Self {
        Self {
            value: &top.value,
            count: top.count,
        }
    }
}

#[derive(Serialize)]
struct DiscoverDocument<'a> {
    relationships: Vec<RelationshipJson<'a>>,
    observations: Vec<ObservationJson<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RelationshipJson<'a> {
    key: String,
    from: EndpointJson<'a>,
    to: EndpointJson<'a>,
    confidence: u32,
    cardinality: &'static str,
    signals: SignalsJson,
    kind: &'static str,
    provenance: ProvenanceJson<'a>,
    observed_at: i64,
}

/// Where a relationship comes from, and the name of its constraint.
#[derive(Serialize)]
struct ProvenanceJson<'a> {
    source: &'static str,
    constraint: Option<&'a str>,
}

impl<'a> From<&'a Provenance> for ProvenanceJson<'a> {
    fn from(provenance: &'a Provenance) -> Self {
        let constraint = match provenance {
            Provenance::Constraint { name } => name.as_deref(),
            Provenance::Inference | Provenance::Override => None,
        };
        Self {
            source: provenance.as_str(),
            constraint,
        }
    }
}

impl<'a> From<&'a Relationship> for RelationshipJson<'a> {
    fn from(relationship: &'a Relationship) -> Self {
        Self {
            key: relationship.key(),
            from: EndpointJson {
                table: relationship.from.table.name(),
                column: &relationship.from.column,
            },
            to: EndpointJson {
                table: relationship.to.table.name(),
                column: &relationship.to.column,
            },
            confidence: relationship.confidence,
            cardinality: relationship.cardinality.as_str(),
            signals: SignalsJson {
                value_overlap: finite(relationship.signals.value_overlap),
                name_similarity: finite(relationship.signals.name_similarity),
                type_match: finite(relationship.signals.type_match),
                cardinality_shape: finite(relationship.signals.cardinality_shape),
            },
            kind: relationship.kind.as_str(),
            provenance: ProvenanceJson::from(&relationship.provenance),
            observed_at: unix_millis(relationship.observed_at),
        }
    }
}

#[derive(Serialize)]
struct EndpointJson<'a> {
    table: &'a str,
    column: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SignalsJson {
    value_overlap: Option<f64>,
    name_similarity: Option<f64>,
    type_match: Option<f64>,
    cardinality_shape: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use noetaxis_core::intelligence::{
        Cardinality, ColumnKind, Endpoint, Exactness, ObservationKind, RelationshipKind, Signals,
    };
    use noetaxis_core::{ColumnMetadata, SchemaId, SchemaMetadata, SourceId, TableId};

    fn table_id(name: &str) -> TableId {
        SchemaId::new(SourceId::new("files"), "main").table(name)
    }

    fn column(kind: ColumnKind) -> ColumnProfile {
        ColumnProfile {
            name: "c".into(),
            declared_type: Some("BIGINT".into()),
            kind,
            null_count: 1,
            null_percent: 100.0 / 3.0,
            distinct_count: 2,
            min: None,
            max: None,
            avg: None,
            top_values: Vec::new(),
            exactness: ColumnExactness::all(Exactness::Exact),
        }
    }

    fn render(write: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> String {
        let mut out = Vec::new();
        write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn profile_keys_are_in_documented_order_with_integers_and_nulls() {
        let mut numeric = column(ColumnKind::Numeric);
        numeric.min = Some(Scalar::Integer(-3));
        numeric.max = Some(Scalar::Float(2.5));
        numeric.avg = Some(f64::NAN);
        let mut text = column(ColumnKind::Text);
        text.name = "n\"ame".into();
        text.declared_type = None;
        text.min = Some(Scalar::Float(f64::INFINITY));
        text.max = Some(Scalar::Text("1425.50".into()));
        text.null_percent = 0.0;
        text.top_values = vec![TopValue {
            value: "ann".into(),
            count: 2,
        }];
        text.exactness = ColumnExactness::all(Exactness::Sampled);
        let report = ProfileReport {
            profiles: vec![
                TableProfile {
                    table: table_id("users"),
                    row_count: 3,
                    row_count_exactness: Exactness::Exact,
                    sample_size: None,
                    sampling: None,
                    column_count: 1,
                    columns: vec![numeric],
                },
                TableProfile {
                    table: table_id("events"),
                    row_count: 11,
                    row_count_exactness: Exactness::Estimated,
                    sample_size: Some(10),
                    sampling: None,
                    column_count: 2,
                    columns: vec![text],
                },
            ],
            observations: vec![Observation {
                table: table_id("events"),
                column: Some("doc".into()),
                kind: ObservationKind::ColumnSkipped,
                reason: "could not identify an equality operator for type json".into(),
            }],
        };

        assert_eq!(
            render(|out| write_profile(out, &report)),
            concat!(
                r#"{"tables":[{"tableName":"users","rowCount":3,"columnCount":1,"columns":["#,
                r#"{"name":"c","type":"BIGINT","kind":"numeric","nullCount":1,"#,
                r#""nullPercent":33.333333333333336,"distinctCount":2,"min":-3,"max":2.5,"#,
                r#""avg":null,"topValues":[],"exactness":{"nullCount":"exact","#,
                r#""distinctCount":"exact","min":"exact","max":"exact","avg":"exact","#,
                r#""topValues":"exact"}}],"rowCountExactness":"exact","sampleSize":null},"#,
                r#"{"tableName":"events","rowCount":11,"columnCount":2,"columns":["#,
                r#"{"name":"n\"ame","type":null,"kind":"text","nullCount":1,"#,
                r#""nullPercent":0.0,"distinctCount":2,"min":null,"max":"1425.50","#,
                r#""avg":null,"topValues":[{"value":"ann","count":2}],"#,
                r#""exactness":{"nullCount":"sampled","distinctCount":"sampled","#,
                r#""min":"sampled","max":"sampled","avg":"sampled","topValues":"sampled"}}],"#,
                r#""rowCountExactness":"estimated","sampleSize":10}],"#,
                r#""observations":[{"schema":"main","table":"events","column":"doc","#,
                r#""kind":"column-skipped","#,
                r#""reason":"could not identify an equality operator for type json"}]}"#,
                "\n"
            )
        );
        assert_eq!(
            render(|out| write_profile(out, &ProfileReport::default())),
            "{\"tables\":[],\"observations\":[]}\n"
        );
    }

    fn relationship(from: (&str, &str), to: (&str, &str)) -> Relationship {
        Relationship {
            from: Endpoint {
                table: table_id(from.0),
                column: from.1.into(),
            },
            to: Endpoint {
                table: table_id(to.0),
                column: to.1.into(),
            },
            confidence: 100,
            cardinality: Cardinality::ManyToOne,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 0.9,
                type_match: 0.85,
                cardinality_shape: 0.8,
            },
            kind: RelationshipKind::Inferred,
            provenance: Provenance::Inference,
            observed_at: UNIX_EPOCH + Duration::from_millis(1_765_843_200_123),
        }
    }

    #[test]
    fn relationship_keys_are_in_documented_order() {
        let mut declared = relationship(("orders", "customer_id"), ("customers", "id"));
        declared.kind = RelationshipKind::Declared;
        declared.provenance = Provenance::Constraint {
            name: Some("orders_customer_id_fkey".into()),
        };
        let mut unnamed = relationship(("items", "order_id"), ("orders", "id"));
        unnamed.kind = RelationshipKind::Declared;
        unnamed.provenance = Provenance::Constraint { name: None };
        let mut overridden = relationship(("refunds", "payment_id"), ("payments", "id"));
        overridden.provenance = Provenance::Override;
        let discovery = Discovery {
            relationships: vec![
                relationship(("payments", "user_id"), ("users", "id")),
                declared,
                unnamed,
                overridden,
            ],
            observations: vec![Observation {
                table: table_id("shipments"),
                column: None,
                kind: ObservationKind::CompositeForeignKey,
                reason: "the foreign key has more than one column".into(),
            }],
        };
        let signals = concat!(
            r#""cardinality":"many-to-one","signals":{"valueOverlap":1.0,"#,
            r#""nameSimilarity":0.9,"typeMatch":0.85,"cardinalityShape":0.8},"#
        );
        assert_eq!(
            render(|out| write_discovery(out, &discovery)),
            [
                r#"{"relationships":[{"key":"payments.user_id->users.id","#,
                r#""from":{"table":"payments","column":"user_id"},"#,
                r#""to":{"table":"users","column":"id"},"confidence":100,"#,
                signals,
                r#""kind":"inferred","provenance":{"source":"inference","constraint":null},"#,
                r#""observedAt":1765843200123},"#,
                r#"{"key":"orders.customer_id->customers.id","#,
                r#""from":{"table":"orders","column":"customer_id"},"#,
                r#""to":{"table":"customers","column":"id"},"confidence":100,"#,
                signals,
                r#""kind":"declared","#,
                r#""provenance":{"source":"constraint","constraint":"orders_customer_id_fkey"},"#,
                r#""observedAt":1765843200123},"#,
                r#"{"key":"items.order_id->orders.id","#,
                r#""from":{"table":"items","column":"order_id"},"#,
                r#""to":{"table":"orders","column":"id"},"confidence":100,"#,
                signals,
                r#""kind":"declared","provenance":{"source":"constraint","constraint":null},"#,
                r#""observedAt":1765843200123},"#,
                r#"{"key":"refunds.payment_id->payments.id","#,
                r#""from":{"table":"refunds","column":"payment_id"},"#,
                r#""to":{"table":"payments","column":"id"},"confidence":100,"#,
                signals,
                r#""kind":"inferred","provenance":{"source":"override","constraint":null},"#,
                r#""observedAt":1765843200123}],"#,
                r#""observations":[{"schema":"main","table":"shipments","column":null,"#,
                r#""kind":"composite-foreign-key","#,
                r#""reason":"the foreign key has more than one column"}]}"#,
                "\n",
            ]
            .concat()
        );
        assert_eq!(
            render(|out| write_discovery(out, &Discovery::default())),
            "{\"relationships\":[],\"observations\":[]}\n"
        );
    }

    #[test]
    fn observed_at_is_in_unix_milliseconds() {
        assert_eq!(unix_millis(UNIX_EPOCH), 0);
        assert_eq!(
            unix_millis(UNIX_EPOCH + Duration::from_millis(1_765_843_200_123)),
            1_765_843_200_123
        );
        assert_eq!(unix_millis(UNIX_EPOCH - Duration::from_millis(1500)), -1500);
    }

    #[test]
    fn tables_follow_the_argument_order_of_their_files() {
        let configs = [
            SourceConfig::new("data/zeta.csv", SourceKind::File, "data/zeta.csv").unwrap(),
            SourceConfig::new("shop.db", SourceKind::Sqlite, "shop.db").unwrap(),
            SourceConfig::new("alpha.CSV", SourceKind::File, "alpha.CSV").unwrap(),
        ];
        let stems = file_stems(&configs);
        assert_eq!(stems, ["zeta", "alpha"]);

        let source = SourceId::new("files");
        let table = |name: &str| TableMetadata {
            id: table_id(name),
            columns: vec![ColumnMetadata {
                name: "id".into(),
                declared_type: Some("BIGINT".into()),
                nullable: true,
                ordinal: 0,
            }],
            constraints: Vec::new(),
        };
        let metadata = SourceMetadata {
            source: source.clone(),
            schemas: vec![SchemaMetadata {
                id: SchemaId::new(source, "main"),
                tables: vec![table("alpha"), table("other"), table("zeta")],
            }],
        };
        let names: Vec<&str> = ordered_tables(&metadata, &stems)
            .iter()
            .map(|table| table.id.name())
            .collect();
        assert_eq!(names, ["zeta", "alpha", "other"]);
    }
}
