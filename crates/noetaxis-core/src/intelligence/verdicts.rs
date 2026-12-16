//! User curation of the inferred relationship graph: verdicts and overrides.
//!
//! A port of the TypeScript implementation's `src/core/discovery/verdicts.ts`,
//! with a strict parser for the `verdicts.json` shape that
//! `docs/migration/datactx-format.md` describes.
//! Verdicts are keyed by [`Relationship::key`]; overrides are full relationships
//! that replace or add edges, upserted by key.

use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use serde_json::{Map, Value};

use super::relationships::{Cardinality, Endpoint, Provenance, Relationship, RelationshipKind};
use super::signals::Signals;
use crate::error::{Error, Result};
use crate::ident::TableId;

/// A user's verdict on an inferred relationship.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// The relationship is real; recorded and otherwise ignored.
    Accepted,
    /// The relationship is wrong and is removed.
    Rejected,
}

impl Verdict {
    /// `accepted` or `rejected`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

/// A verdicts document with every override resolved to the tables of a source.
///
/// Every override is a relationship of kind [`RelationshipKind::Inferred`] with
/// the provenance [`Provenance::Override`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VerdictsDocument {
    /// The verdict per relationship key.
    pub verdicts: BTreeMap<String, Verdict>,
    /// The relationships that replace or add edges, in document order.
    pub overrides: Vec<Relationship>,
}

/// A verdicts document as [`parse_verdicts`] reads it, before its overrides are
/// resolved to tables with [`ParsedVerdicts::resolve`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParsedVerdicts {
    /// The verdict per relationship key.
    pub verdicts: BTreeMap<String, Verdict>,
    /// The overrides, with bare table names, in document order.
    pub overrides: Vec<OverrideRelationship>,
}

/// An override relationship as a document states it, with bare table names.
#[derive(Debug, Clone, PartialEq)]
pub struct OverrideRelationship {
    /// The referencing column.
    pub from: OverrideEndpoint,
    /// The referenced column.
    pub to: OverrideEndpoint,
    /// The confidence from 0 to 100.
    pub confidence: u32,
    /// The cardinality.
    pub cardinality: Cardinality,
    /// The signals.
    pub signals: Signals,
}

/// One end of an override relationship.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideEndpoint {
    /// The bare table name.
    pub table: String,
    /// The column name.
    pub column: String,
}

impl OverrideRelationship {
    /// The relationship key, `from_table.from_column->to_table.to_column`, as
    /// [`Relationship::key`] writes it.
    pub fn key(&self) -> String {
        format!(
            "{}.{}->{}.{}",
            self.from.table, self.from.column, self.to.table, self.to.column
        )
    }
}

/// What [`apply_verdicts`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CurationSummary {
    /// The number of input relationships removed by a rejection.
    pub rejected: usize,
    /// The number of overrides that replaced a relationship of the same key.
    pub overridden: usize,
    /// The number of overrides that added a new key.
    pub added: usize,
}

/// The relationships after curation, and what curation did.
#[derive(Debug, Clone, PartialEq)]
pub struct CuratedRelationships {
    /// The curated relationships.
    pub relationships: Vec<Relationship>,
    /// The counts of what changed.
    pub summary: CurationSummary,
}

impl ParsedVerdicts {
    /// This document with every override's tables resolved among `tables` by
    /// bare name, the first match winning.
    ///
    /// Every override becomes a relationship of kind
    /// [`RelationshipKind::Inferred`] with the provenance
    /// [`Provenance::Override`], observed at `observed_at`.
    ///
    /// An override that names a table not in `tables` is an
    /// [`Error::Config`] whose field is the JSON path of that table name.
    /// This is stricter than the oracle, which keeps such an override in the
    /// curated list, where the semantic model then ignores it.
    pub fn resolve(&self, tables: &[TableId], observed_at: SystemTime) -> Result<VerdictsDocument> {
        let endpoint = |index: usize, side: &str, raw: &OverrideEndpoint| -> Result<Endpoint> {
            let table = tables
                .iter()
                .find(|table| table.name() == raw.table)
                .ok_or_else(|| {
                    Error::config(
                        format!("$.overrides[{index}].{side}.table"),
                        format!("no table of the source is named `{}`", raw.table),
                    )
                })?;
            Ok(Endpoint {
                table: table.clone(),
                column: raw.column.clone(),
            })
        };
        let overrides = self
            .overrides
            .iter()
            .enumerate()
            .map(|(index, raw)| {
                Ok(Relationship {
                    from: endpoint(index, "from", &raw.from)?,
                    to: endpoint(index, "to", &raw.to)?,
                    confidence: raw.confidence,
                    cardinality: raw.cardinality,
                    signals: raw.signals,
                    kind: RelationshipKind::Inferred,
                    provenance: Provenance::Override,
                    observed_at,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(VerdictsDocument {
            verdicts: self.verdicts.clone(),
            overrides,
        })
    }
}

/// Applies `document` to `relationships`: drops every relationship whose key is
/// rejected, then upserts every override by key, skipping an override whose own
/// key is rejected.
///
/// A replaced relationship keeps its position and a new one is appended.
/// Without a document the relationships are returned unchanged.
/// Applying the same document to its own result returns that result again.
pub fn apply_verdicts(
    relationships: &[Relationship],
    document: Option<&VerdictsDocument>,
) -> CuratedRelationships {
    let Some(document) = document else {
        return CuratedRelationships {
            relationships: relationships.to_vec(),
            summary: CurationSummary::default(),
        };
    };
    let is_rejected = |key: &str| document.verdicts.get(key) == Some(&Verdict::Rejected);

    let mut curated = Curated::default();
    let mut rejected = 0;
    for relationship in relationships {
        if is_rejected(&relationship.key()) {
            rejected += 1;
        } else {
            curated.upsert(relationship.clone());
        }
    }

    let mut overridden = 0;
    let mut added = 0;
    for relationship in &document.overrides {
        if is_rejected(&relationship.key()) {
            continue;
        }
        if curated.upsert(relationship.clone()) {
            overridden += 1;
        } else {
            added += 1;
        }
    }

    CuratedRelationships {
        relationships: curated.relationships,
        summary: CurationSummary {
            rejected,
            overridden,
            added,
        },
    }
}

/// Relationships keyed by [`Relationship::key`] in first-insertion order, as a
/// JavaScript `Map` keeps them.
#[derive(Default)]
struct Curated {
    relationships: Vec<Relationship>,
    positions: HashMap<String, usize>,
}

impl Curated {
    /// Replaces the relationship of the same key in place, or appends
    /// `relationship`; returns whether one was replaced.
    fn upsert(&mut self, relationship: Relationship) -> bool {
        let key = relationship.key();
        match self
            .positions
            .get(&key)
            .and_then(|&position| self.relationships.get_mut(position))
        {
            Some(existing) => {
                *existing = relationship;
                true
            }
            None => {
                self.positions.insert(key, self.relationships.len());
                self.relationships.push(relationship);
                false
            }
        }
    }
}

/// Parses a verdicts document: a JSON object with an optional `verdicts` object
/// mapping relationship keys to `"accepted"` or `"rejected"`, and an optional
/// `overrides` array of relationships.
///
/// An override has `from` and `to`, each an object of exactly a string `table`
/// and a string `column`, an integer `confidence` from 0 to 100, a
/// `cardinality` of `"many-to-one"` or `"one-to-one"`, and `signals`, an object
/// of exactly the numbers `valueOverlap`, `nameSimilarity`, `typeMatch` and
/// `cardinalityShape`, each from 0 to 1.
/// It may also carry the `key` that `noetaxis discover` writes, which must then
/// be its own key, and the `kind`, `provenance` and `observedAt` that
/// `noetaxis discover` writes, which are ignored, so a relationship copied from
/// its output parses: an override is always inferred, with the provenance
/// `override`.
///
/// Invalid JSON, another shape, an unknown key and a missing or invalid field
/// are an [`Error::Config`] whose field is the JSON path at fault, such as
/// `$.overrides[0].confidence`.
pub fn parse_verdicts(text: &str) -> Result<ParsedVerdicts> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| Error::config("$", format!("invalid JSON: {error}")))?;
    let document = object(&value, "$", &["verdicts", "overrides"])?;

    let mut verdicts = BTreeMap::new();
    if let Some(value) = document.get("verdicts") {
        let Value::Object(entries) = value else {
            return Err(expected("$.verdicts", "an object", value));
        };
        for (key, value) in entries {
            let verdict = match value.as_str() {
                Some("accepted") => Verdict::Accepted,
                Some("rejected") => Verdict::Rejected,
                _ => {
                    return Err(expected(
                        &format!("$.verdicts[{}]", Value::String(key.clone())),
                        "\"accepted\" or \"rejected\"",
                        value,
                    ));
                }
            };
            verdicts.insert(key.clone(), verdict);
        }
    }

    let mut overrides = Vec::new();
    if let Some(value) = document.get("overrides") {
        let Value::Array(items) = value else {
            return Err(expected("$.overrides", "an array", value));
        };
        for (index, item) in items.iter().enumerate() {
            overrides.push(parse_override(&format!("$.overrides[{index}]"), item)?);
        }
    }

    Ok(ParsedVerdicts {
        verdicts,
        overrides,
    })
}

/// One override relationship at `path`.
fn parse_override(path: &str, value: &Value) -> Result<OverrideRelationship> {
    let fields = object(
        value,
        path,
        &[
            "key",
            "from",
            "to",
            "confidence",
            "cardinality",
            "signals",
            "kind",
            "provenance",
            "observedAt",
        ],
    )?;
    let from = parse_endpoint(&format!("{path}.from"), required(fields, path, "from")?)?;
    let to = parse_endpoint(&format!("{path}.to"), required(fields, path, "to")?)?;

    let confidence_path = format!("{path}.confidence");
    let confidence_value = required(fields, path, "confidence")?;
    let confidence = confidence_value
        .as_u64()
        .filter(|confidence| *confidence <= 100)
        .and_then(|confidence| u32::try_from(confidence).ok())
        .ok_or_else(|| {
            expected(
                &confidence_path,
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
    let signals_fields = object(
        required(fields, path, "signals")?,
        &signals_path,
        &[
            "valueOverlap",
            "nameSimilarity",
            "typeMatch",
            "cardinalityShape",
        ],
    )?;
    let signal = |name: &str| -> Result<f64> {
        let value = required(signals_fields, &signals_path, name)?;
        value
            .as_f64()
            .filter(|number| (0.0..=1.0).contains(number))
            .ok_or_else(|| {
                expected(
                    &format!("{signals_path}.{name}"),
                    "a number from 0 to 1",
                    value,
                )
            })
    };
    let signals = Signals {
        value_overlap: signal("valueOverlap")?,
        name_similarity: signal("nameSimilarity")?,
        type_match: signal("typeMatch")?,
        cardinality_shape: signal("cardinalityShape")?,
    };

    let relationship = OverrideRelationship {
        from,
        to,
        confidence,
        cardinality,
        signals,
    };
    if let Some(key) = fields.get("key") {
        let own = relationship.key();
        if key.as_str() != Some(own.as_str()) {
            return Err(expected(
                &format!("{path}.key"),
                &format!("the relationship's own key \"{own}\""),
                key,
            ));
        }
    }
    Ok(relationship)
}

/// One override endpoint at `path`.
fn parse_endpoint(path: &str, value: &Value) -> Result<OverrideEndpoint> {
    let fields = object(value, path, &["table", "column"])?;
    let text = |name: &str| -> Result<String> {
        let value = required(fields, path, name)?;
        value
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| expected(&format!("{path}.{name}"), "a string", value))
    };
    Ok(OverrideEndpoint {
        table: text("table")?,
        column: text("column")?,
    })
}

/// The fields of the object `value` at `path`, which may hold only `allowed`
/// keys.
fn object<'a>(value: &'a Value, path: &str, allowed: &[&str]) -> Result<&'a Map<String, Value>> {
    let Value::Object(fields) = value else {
        return Err(expected(path, "an object", value));
    };
    if let Some(key) = fields.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(Error::config(
            path,
            format!(
                "unknown key \"{key}\"; expected only {}",
                allowed
                    .iter()
                    .map(|allowed| format!("\"{allowed}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(fields)
}

/// The value of the required field `name` of the object at `path`.
fn required<'a>(fields: &'a Map<String, Value>, path: &str, name: &str) -> Result<&'a Value> {
    fields
        .get(name)
        .ok_or_else(|| Error::config(path, format!("missing required key \"{name}\"")))
}

/// The error for `found` at `path` where `what` was expected.
fn expected(path: &str, what: &str, found: &Value) -> Error {
    Error::config(path, format!("expected {what}, found {}", describe(found)))
}

/// A short description of a JSON value for an error message.
fn describe(value: &Value) -> String {
    match value {
        Value::Array(_) => "an array".to_string(),
        Value::Object(_) => "an object".to_string(),
        scalar => scalar.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::stub::metadata;
    use super::*;

    fn relationship(from: (&str, &str), to: (&str, &str)) -> Relationship {
        Relationship {
            from: Endpoint {
                table: metadata(from.0, &[]).id,
                column: from.1.into(),
            },
            to: Endpoint {
                table: metadata(to.0, &[]).id,
                column: to.1.into(),
            },
            confidence: 90,
            cardinality: Cardinality::ManyToOne,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 1.0,
                type_match: 1.0,
                cardinality_shape: 1.0,
            },
            kind: RelationshipKind::Inferred,
            provenance: Provenance::Override,
            observed_at: observed_at(),
        }
    }

    /// The observation time the tests resolve overrides at.
    fn observed_at() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_765_843_200_000)
    }

    fn payments_users() -> Relationship {
        relationship(("payments", "user_id"), ("users", "id"))
    }

    fn events_users() -> Relationship {
        relationship(("events", "user_id"), ("users", "id"))
    }

    fn document(
        verdicts: &[(&Relationship, Verdict)],
        overrides: Vec<Relationship>,
    ) -> VerdictsDocument {
        VerdictsDocument {
            verdicts: verdicts
                .iter()
                .map(|(relationship, verdict)| (relationship.key(), *verdict))
                .collect(),
            overrides,
        }
    }

    /// Oracle: "applyVerdicts is a no-op without a verdicts doc".
    #[test]
    fn apply_verdicts_is_a_no_op_without_a_verdicts_doc() {
        let curated = apply_verdicts(&[payments_users()], None);
        assert_eq!(curated.relationships, [payments_users()]);
        assert_eq!(curated.summary, CurationSummary::default());
    }

    /// Oracle: "applyVerdicts drops rejected edges".
    #[test]
    fn apply_verdicts_drops_rejected_edges() {
        let doc = document(&[(&payments_users(), Verdict::Rejected)], Vec::new());
        let curated = apply_verdicts(&[payments_users(), events_users()], Some(&doc));
        assert_eq!(curated.relationships, [events_users()]);
        assert_eq!(curated.summary.rejected, 1);

        // An accepted verdict changes nothing.
        let doc = document(&[(&payments_users(), Verdict::Accepted)], Vec::new());
        let curated = apply_verdicts(&[payments_users()], Some(&doc));
        assert_eq!(curated.relationships, [payments_users()]);
        assert_eq!(curated.summary, CurationSummary::default());
    }

    /// Oracle: "applyVerdicts upserts overrides by key".
    #[test]
    fn apply_verdicts_upserts_overrides_by_key() {
        let mut edited = payments_users();
        edited.confidence = 100;
        let manual = relationship(("orders", "user_id"), ("users", "id"));
        let doc = document(&[], vec![edited.clone(), manual.clone()]);

        let curated = apply_verdicts(&[events_users(), payments_users()], Some(&doc));
        // The replaced edge keeps its position and the new one is appended.
        assert_eq!(curated.relationships, [events_users(), edited, manual]);
        assert_eq!(
            curated.summary,
            CurationSummary {
                rejected: 0,
                overridden: 1,
                added: 1
            }
        );
    }

    /// Oracle: "applyVerdicts: a rejected key also removes a matching override".
    #[test]
    fn apply_verdicts_a_rejected_key_also_removes_a_matching_override() {
        let manual = relationship(("orders", "user_id"), ("users", "id"));
        let doc = document(&[(&manual, Verdict::Rejected)], vec![manual.clone()]);
        let curated = apply_verdicts(&[], Some(&doc));
        assert!(curated.relationships.is_empty());
        assert_eq!(curated.summary, CurationSummary::default());
    }

    /// Oracle: "applyVerdicts is idempotent on a curated list".
    #[test]
    fn apply_verdicts_is_idempotent_on_a_curated_list() {
        let mut edited = payments_users();
        edited.confidence = 100;
        let manual = relationship(("orders", "user_id"), ("users", "id"));
        let doc = document(
            &[(&events_users(), Verdict::Rejected)],
            vec![edited, manual],
        );
        let once = apply_verdicts(&[payments_users(), events_users()], Some(&doc)).relationships;
        let twice = apply_verdicts(&once, Some(&doc)).relationships;
        assert_eq!(twice, once);
    }

    #[test]
    fn a_duplicate_key_keeps_its_first_position_and_last_value() {
        let mut later = payments_users();
        later.confidence = 70;
        let doc = VerdictsDocument::default();
        let curated = apply_verdicts(
            &[payments_users(), events_users(), later.clone()],
            Some(&doc),
        );
        assert_eq!(curated.relationships, [later, events_users()]);
    }

    #[test]
    fn parse_verdicts_reads_the_documented_shape() {
        let parsed = parse_verdicts(
            r#"{
              "verdicts": {"events.user_id->users.id": "rejected", "a.b->c.d": "accepted"},
              "overrides": [{
                "key": "orders.user_id->users.id",
                "from": {"table": "orders", "column": "user_id"},
                "to": {"table": "users", "column": "id"},
                "confidence": 100,
                "cardinality": "one-to-one",
                "signals": {"valueOverlap": 1, "nameSimilarity": 0.5, "typeMatch": 1, "cardinalityShape": 0.8}
              }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            parsed.verdicts.get("events.user_id->users.id"),
            Some(&Verdict::Rejected)
        );
        assert_eq!(parsed.verdicts.get("a.b->c.d"), Some(&Verdict::Accepted));
        let manual = &parsed.overrides[0];
        assert_eq!(manual.key(), "orders.user_id->users.id");
        assert_eq!(manual.cardinality, Cardinality::OneToOne);
        assert_eq!(manual.signals.name_similarity, 0.5);

        // Both keys are optional.
        assert_eq!(parse_verdicts("{}").unwrap(), ParsedVerdicts::default());
    }

    /// A relationship copied from the output of `noetaxis discover` parses as an
    /// override: its kind, provenance and observation time are ignored, and it
    /// resolves as an inferred relationship with the provenance `override`.
    #[test]
    fn a_relationship_copied_from_discover_parses_as_an_override() {
        let parsed = parse_verdicts(
            r#"{"overrides": [{
                "key": "payments.user_id->users.id",
                "from": {"table": "payments", "column": "user_id"},
                "to": {"table": "users", "column": "id"},
                "confidence": 90, "cardinality": "many-to-one",
                "signals": {"valueOverlap": 1, "nameSimilarity": 1, "typeMatch": 1, "cardinalityShape": 1},
                "kind": "declared",
                "provenance": {"type": "constraint", "name": "fk_payments_user"},
                "observedAt": 1765843200000
            }]}"#,
        )
        .unwrap();
        let tables = [metadata("users", &[]).id, metadata("payments", &[]).id];
        let resolved = parsed.resolve(&tables, observed_at()).unwrap();
        assert_eq!(resolved.overrides, [payments_users()]);
        assert_eq!(resolved.overrides[0].kind, RelationshipKind::Inferred);
        assert_eq!(resolved.overrides[0].provenance, Provenance::Override);
    }

    #[test]
    fn parse_verdicts_refuses_anything_else_with_the_path_at_fault() {
        let valid = r#"{"from": {"table": "a", "column": "b"}, "to": {"table": "c", "column": "d"},
            "confidence": 90, "cardinality": "many-to-one",
            "signals": {"valueOverlap": 1, "nameSimilarity": 1, "typeMatch": 1, "cardinalityShape": 1}}"#;
        assert!(parse_verdicts(&format!(r#"{{"overrides": [{valid}]}}"#)).is_ok());
        let with = |field: &str, value: &str| {
            let mut object: Map<String, Value> = serde_json::from_str(valid).unwrap();
            object.insert(field.into(), serde_json::from_str(value).unwrap());
            format!(r#"{{"overrides": [{}]}}"#, Value::Object(object))
        };
        let cases = [
            ("not json".to_string(), "$"),
            ("[]".to_string(), "$"),
            (r#"{"verdict": {}}"#.to_string(), "$"),
            (r#"{"verdicts": []}"#.to_string(), "$.verdicts"),
            (r#"{"verdicts": null}"#.to_string(), "$.verdicts"),
            (
                r#"{"verdicts": {"a.b->c.d": "maybe"}}"#.to_string(),
                "$.verdicts[\"a.b->c.d\"]",
            ),
            (r#"{"overrides": {}}"#.to_string(), "$.overrides"),
            (r#"{"overrides": [1]}"#.to_string(), "$.overrides[0]"),
            (with("confidence", "101"), "$.overrides[0].confidence"),
            (with("confidence", "1.5"), "$.overrides[0].confidence"),
            (
                with("cardinality", "\"many\""),
                "$.overrides[0].cardinality",
            ),
            (with("from", r#"{"table": "a"}"#), "$.overrides[0].from"),
            (
                with("to", r#"{"table": 1, "column": "d"}"#),
                "$.overrides[0].to.table",
            ),
            (
                with("signals", r#"{"valueOverlap": 1}"#),
                "$.overrides[0].signals",
            ),
            (with("extra", "1"), "$.overrides[0]"),
            (with("key", "\"c.d->a.b\""), "$.overrides[0].key"),
        ];
        for (text, path) in cases {
            match parse_verdicts(&text) {
                Err(Error::Config { field, .. }) => assert_eq!(field, path, "{text}"),
                other => panic!("{text}: {other:?}"),
            }
        }

        let mut signals: Map<String, Value> =
            serde_json::from_str(r#"{"valueOverlap": 1, "nameSimilarity": 1, "typeMatch": 1}"#)
                .unwrap();
        signals.insert("cardinalityShape".into(), Value::from(1.5));
        match parse_verdicts(&with("signals", &Value::Object(signals).to_string())) {
            Err(Error::Config { field, message }) => {
                assert_eq!(field, "$.overrides[0].signals.cardinalityShape");
                assert_eq!(message, "expected a number from 0 to 1, found 1.5");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn resolve_maps_bare_table_names_and_refuses_an_unknown_table() {
        let parsed = parse_verdicts(
            r#"{"verdicts": {"x.y->z.w": "rejected"}, "overrides": [{
                "from": {"table": "payments", "column": "user_id"},
                "to": {"table": "users", "column": "id"},
                "confidence": 90, "cardinality": "many-to-one",
                "signals": {"valueOverlap": 1, "nameSimilarity": 1, "typeMatch": 1, "cardinalityShape": 1}
            }]}"#,
        )
        .unwrap();
        let tables = [metadata("users", &[]).id, metadata("payments", &[]).id];
        let resolved = parsed.resolve(&tables, observed_at()).unwrap();
        assert_eq!(resolved.overrides, [payments_users()]);
        assert_eq!(resolved.verdicts, parsed.verdicts);

        match parsed.resolve(&tables[..1], observed_at()) {
            Err(Error::Config { field, message }) => {
                assert_eq!(field, "$.overrides[0].from.table");
                assert_eq!(message, "no table of the source is named `payments`");
            }
            other => panic!("{other:?}"),
        }
    }
}
