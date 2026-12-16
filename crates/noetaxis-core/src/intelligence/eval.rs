//! The engine evaluation: deterministic cases graded against what the engine
//! derives from a source.
//!
//! A port of the grading of the TypeScript implementation's
//! `src/evals/run-engine.ts`, the `EngineCase` shape of `src/evals/types.ts`
//! and the summary line of `src/evals/report.ts`.
//! A case of kind `relationship` asserts an inferred edge, `entity` an entity of
//! the semantic model, `metric` a metric request that compiles or is refused,
//! and `term` a phrase that resolves to a target; any other kind fails.
//! Grading is pure: [`grade`] reads the relationships and the model the caller
//! derived, and sends no statement.
//!
//! Where the oracle's grader throws, on a case of a known kind without the field
//! it needs, [`grade`] reports that case as [`Outcome::Error`] and grades the
//! others.

use serde::Deserialize;
use serde_json::Value;

use super::metric::{CompileResult, MetricRequest, compile_metric, js_number};
use super::relationships::Relationship;
use super::semantic::SemanticModel;
use super::terms::{ResolveOptions, build_term_catalog, format_target, resolve_terms};
use crate::error::{Error, Result};

/// One deterministic case of the engine evaluation, as a case file holds it.
///
/// Fields carry the oracle's camelCase names, and unknown fields, such as the
/// human-readable `describe`, are ignored.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineCase {
    /// The case id, reported with its result.
    pub id: String,
    /// `relationship`, `entity`, `metric` or `term`; any other kind fails.
    pub kind: String,
    /// `relationship`: the key of the edge, such as
    /// `payments.user_id->users.id`.
    pub edge: Option<String>,
    /// `relationship`: when `true`, the edge must not be inferred.
    pub absent: Option<bool>,
    /// `relationship`: the lowest confidence the edge may have, 0 when absent.
    pub min_confidence: Option<f64>,
    /// `entity`: the entity name.
    pub entity: Option<String>,
    /// `entity`: the table the entity must be derived from, unchecked when
    /// absent or empty.
    pub table: Option<String>,
    /// `entity`: the measure names the entity must have.
    pub measures: Option<Vec<String>>,
    /// `entity`: the dimension names the entity must have.
    pub dimensions: Option<Vec<String>>,
    /// `metric`: the metric request to compile.
    pub metric: Option<MetricCase>,
    /// `metric`: when `true`, the request must be refused instead of compiled.
    pub expect_refusal: Option<bool>,
    /// `term`: the phrase to resolve.
    pub term: Option<String>,
    /// `term`: the formatted target the phrase must resolve to, such as
    /// `sum_amount` or `users.plan`; see [`format_target`].
    pub resolves_to: Option<String>,
}

/// The metric request of a `metric` [`EngineCase`].
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricCase {
    /// The measure name.
    pub metric: Option<String>,
    /// The dimension names, none when absent.
    pub dimensions: Option<Vec<String>>,
}

/// How a case came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The engine derived what the case asserts.
    Pass,
    /// The engine did not derive what the case asserts.
    Fail,
    /// The case could not be graded.
    Error,
}

impl Outcome {
    /// `pass`, `fail` or `error`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Error => "error",
        }
    }
}

/// The result of one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseResult {
    /// The case id.
    pub id: String,
    /// The outcome.
    pub outcome: Outcome,
    /// Why the case failed or could not be graded, and empty when it passed.
    pub detail: String,
}

/// The results of every case, in case order, and their counts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SuiteReport {
    /// One result per case, in case order.
    pub results: Vec<CaseResult>,
    /// How many cases passed.
    pub passed: usize,
    /// How many cases failed.
    pub failed: usize,
    /// How many cases could not be graded.
    pub errored: usize,
}

/// Parses a case file: a JSON array of case objects, each with a string `id`
/// and a string `kind`; see [`EngineCase`].
///
/// Invalid JSON, a value that is not an array, an entry that is not an object,
/// an entry without an `id` or a `kind` and a field of the wrong type are an
/// [`Error::Config`] whose field is the JSON path at fault, such as `$[2]`.
/// An empty array is no case.
pub fn parse_cases(text: &str) -> Result<Vec<EngineCase>> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| Error::config("$", format!("invalid JSON: {error}")))?;
    let Value::Array(items) = value else {
        return Err(Error::config("$", "expected an array of cases"));
    };
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let path = format!("$[{index}]");
            if !item.is_object() {
                return Err(Error::config(path, "expected a case object"));
            }
            serde_json::from_value(item).map_err(|error| Error::config(path, error.to_string()))
        })
        .collect()
}

/// Grades every case against the inferred `relationships` and the semantic
/// `model`, in case order, as the oracle's `runEngineSuite` grades them:
///
/// - `relationship`: an `absent` edge fails when it is inferred; any other edge
///   fails when it is not inferred, listing the inferred keys that start with
///   the part of the edge before its first dot, or when its confidence is below
///   `minConfidence`.
/// - `entity`: fails when no entity has the name, when the table differs, and
///   for each missing measure and dimension, every problem joined by `; `.
/// - `metric`: compiles the request with [`compile_metric`]; with
///   `expectRefusal` it passes only when refused, otherwise only when compiled.
/// - `term`: resolves the phrase with [`resolve_terms`] and its default options
///   over [`build_term_catalog`]; it passes only when `resolvesTo` is the
///   [`format_target`] of a result.
/// - any other kind fails.
///
/// A case of a known kind without the field its grading needs, an `edge`, a
/// `metric` with a `metric` name or a `term`, is [`Outcome::Error`], and the
/// other cases are still graded.
pub fn grade(
    cases: &[EngineCase],
    relationships: &[Relationship],
    model: &SemanticModel,
) -> SuiteReport {
    let results: Vec<CaseResult> = cases
        .iter()
        .map(|case| {
            let (outcome, detail) = match grade_case(case, relationships, model) {
                Ok(detail) if detail.is_empty() => (Outcome::Pass, detail),
                Ok(detail) => (Outcome::Fail, detail),
                Err(message) => (Outcome::Error, message),
            };
            CaseResult {
                id: case.id.clone(),
                outcome,
                detail,
            }
        })
        .collect();
    let count = |outcome: Outcome| {
        results
            .iter()
            .filter(|result| result.outcome == outcome)
            .count()
    };
    SuiteReport {
        passed: count(Outcome::Pass),
        failed: count(Outcome::Fail),
        errored: count(Outcome::Error),
        results,
    }
}

/// The detail of one case, empty when it passes, or the message of a grading
/// error.
fn grade_case(
    case: &EngineCase,
    relationships: &[Relationship],
    model: &SemanticModel,
) -> std::result::Result<String, String> {
    match case.kind.as_str() {
        "relationship" => grade_relationship(case, relationships),
        "entity" => Ok(grade_entity(case, model)),
        "metric" => grade_metric(case, relationships, model),
        "term" => grade_term(case, model),
        other => Ok(format!("unknown case kind \"{other}\"")),
    }
}

/// The oracle's `gradeRelationship`.
fn grade_relationship(
    case: &EngineCase,
    relationships: &[Relationship],
) -> std::result::Result<String, String> {
    let found = case
        .edge
        .as_ref()
        .and_then(|edge| relationships.iter().find(|rel| rel.key() == *edge));
    if case.absent == Some(true) {
        return Ok(found.map_or_else(String::new, |rel| {
            format!(
                "edge was inferred at {}% but must be absent",
                rel.confidence
            )
        }));
    }
    let Some(found) = found else {
        let Some(edge) = &case.edge else {
            return Err("relationship case has no \"edge\"".to_string());
        };
        let prefix = edge.split('.').next().unwrap_or_default();
        let near: Vec<String> = relationships
            .iter()
            .map(Relationship::key)
            .filter(|key| key.starts_with(prefix))
            .collect();
        return Ok(if near.is_empty() {
            "edge not inferred".to_string()
        } else {
            format!("edge not inferred (found: {})", near.join(", "))
        });
    };
    let floor = case.min_confidence.unwrap_or(0.0);
    Ok(if f64::from(found.confidence) < floor {
        format!(
            "confidence {}% below floor {}%",
            found.confidence,
            js_number(floor)
        )
    } else {
        String::new()
    })
}

/// `names` without repeats, in first-seen order, joined by `, `, and `none`
/// when there is none.
fn have(names: &[&str]) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for name in names {
        if !unique.contains(name) {
            unique.push(name);
        }
    }
    if unique.is_empty() {
        "none".to_string()
    } else {
        unique.join(", ")
    }
}

/// The oracle's `gradeEntity`.
fn grade_entity(case: &EngineCase, model: &SemanticModel) -> String {
    let Some(entity) = model
        .entities
        .iter()
        .find(|entity| case.entity.as_ref() == Some(&entity.name))
    else {
        let names: Vec<&str> = model
            .entities
            .iter()
            .map(|entity| entity.name.as_str())
            .collect();
        return format!("entity not derived (have: {})", names.join(", "));
    };
    let mut problems = Vec::new();
    if let Some(table) = case.table.as_deref().filter(|table| !table.is_empty())
        && entity.table != table
    {
        problems.push(format!("table {}, expected {table}", entity.table));
    }
    let measures: Vec<&str> = entity
        .measures
        .iter()
        .map(|measure| measure.name.as_str())
        .collect();
    for name in case.measures.iter().flatten() {
        if !measures.contains(&name.as_str()) {
            problems.push(format!(
                "missing measure {name} (have: {})",
                have(&measures)
            ));
        }
    }
    let dimensions: Vec<&str> = entity
        .dimensions
        .iter()
        .map(|dimension| dimension.name.as_str())
        .collect();
    for name in case.dimensions.iter().flatten() {
        if !dimensions.contains(&name.as_str()) {
            problems.push(format!(
                "missing dimension {name} (have: {})",
                have(&dimensions)
            ));
        }
    }
    problems.join("; ")
}

/// The oracle's `gradeMetric`.
fn grade_metric(
    case: &EngineCase,
    relationships: &[Relationship],
    model: &SemanticModel,
) -> std::result::Result<String, String> {
    let Some(metric) = &case.metric else {
        return Err("metric case has no \"metric\"".to_string());
    };
    let Some(name) = &metric.metric else {
        return Err("metric case has no \"metric.metric\"".to_string());
    };
    let request = MetricRequest {
        metric: name.clone(),
        dimensions: metric.dimensions.clone().unwrap_or_default(),
        filters: Vec::new(),
    };
    let compiled = compile_metric(model, relationships, &request);
    Ok(match (compiled, case.expect_refusal == Some(true)) {
        (CompileResult::Compiled { sql }, true) => {
            format!("compiled but should have been refused:\n    {sql}")
        }
        (CompileResult::Refused { reason }, false) => format!("refused: {reason}"),
        (CompileResult::Refused { .. }, true) | (CompileResult::Compiled { .. }, false) => {
            String::new()
        }
    })
}

/// The oracle's `gradeTerm`.
fn grade_term(case: &EngineCase, model: &SemanticModel) -> std::result::Result<String, String> {
    let Some(term) = &case.term else {
        return Err("term case has no \"term\"".to_string());
    };
    let catalog = build_term_catalog(model);
    let results = resolve_terms(&catalog, term, &ResolveOptions::default());
    if results.is_empty() {
        return Ok("no match".to_string());
    }
    let targets: Vec<String> = results
        .iter()
        .map(|result| format_target(&result.entry.target))
        .collect();
    // Without `resolvesTo` the oracle looks for `undefined` among the targets,
    // never finds it, and prints it as `undefined`.
    let expected = case.resolves_to.as_ref();
    if expected.is_some_and(|expected| targets.contains(expected)) {
        return Ok(String::new());
    }
    Ok(format!(
        "resolved to {}, expected {}",
        first_three(&targets),
        expected.map_or("undefined", String::as_str)
    ))
}

/// The first three of `targets`, joined by `, `.
fn first_three(targets: &[String]) -> String {
    targets
        .iter()
        .take(3)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The oracle's summary line of a report:
/// `engine: <passed>/<total> passed (<percent>%)`, then `, <n> failed` and
/// `, <n> errored` when not zero.
///
/// The percent is `passed / total * 100` with one decimal, as JavaScript's
/// `toFixed(1)` writes it, and `0.0` when there is no case.
pub fn summary_line(report: &SuiteReport) -> String {
    let total = report.results.len();
    let score = if total > 0 {
        report.passed as f64 / total as f64
    } else {
        0.0
    };
    let mut line = format!(
        "engine: {}/{total} passed ({}%)",
        report.passed,
        to_fixed_one(score * 100.0)
    );
    if report.failed > 0 {
        line.push_str(&format!(", {} failed", report.failed));
    }
    if report.errored > 0 {
        line.push_str(&format!(", {} errored", report.errored));
    }
    line
}

/// A non-negative `value` with one decimal, as JavaScript's `toFixed(1)` writes
/// it: rounded on its exact decimal expansion, a tie going up.
fn to_fixed_one(value: f64) -> String {
    // Rust writes the exact decimal digits of a float to any precision, and 60
    // decimals hold every digit that decides the rounding.
    let exact = format!("{value:.60}");
    let (whole, fraction) = exact.split_once('.').unwrap_or((&exact, ""));
    let mut digits = fraction.chars().filter_map(|digit| digit.to_digit(10));
    let tenth = u64::from(digits.next().unwrap_or(0));
    let round_up = u64::from(digits.next().unwrap_or(0) >= 5);
    let tenths = whole.parse::<u64>().unwrap_or(0) * 10 + tenth + round_up;
    format!("{}.{}", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::super::relationships::{Cardinality, Endpoint, Provenance, RelationshipKind};
    use super::super::semantic::{
        Aggregation, DimensionKind, SemanticDimension, SemanticEntity, SemanticMeasure,
    };
    use super::super::signals::Signals;
    use super::*;
    use crate::ident::{SchemaId, SourceId};

    fn dimension(name: &str) -> SemanticDimension {
        SemanticDimension {
            name: name.into(),
            column: name.into(),
            kind: DimensionKind::Categorical,
            grain: None,
            values: None,
            description: None,
            synonyms: None,
        }
    }

    fn measure(table: &str, name: &str, agg: Aggregation, column: Option<&str>) -> SemanticMeasure {
        SemanticMeasure {
            name: name.into(),
            agg,
            column: column.map(str::to_string),
            grain: table.into(),
            description: None,
            synonyms: None,
        }
    }

    fn entity(
        name: &str,
        table: &str,
        dimensions: Vec<SemanticDimension>,
        measures: Vec<SemanticMeasure>,
    ) -> SemanticEntity {
        SemanticEntity {
            name: name.into(),
            table: table.into(),
            description: None,
            synonyms: Vec::new(),
            dimensions,
            measures,
            belongs_to: Vec::new(),
            has_many: Vec::new(),
            has_one: Vec::new(),
        }
    }

    /// Customers and their orders; `sum_amount` has the synonym `revenue`.
    fn model() -> SemanticModel {
        SemanticModel {
            entities: vec![
                entity(
                    "Customer",
                    "customers",
                    vec![dimension("region")],
                    vec![measure(
                        "customers",
                        "customers_count",
                        Aggregation::Count,
                        None,
                    )],
                ),
                entity(
                    "Order",
                    "orders",
                    vec![dimension("status")],
                    vec![
                        measure("orders", "orders_count", Aggregation::Count, None),
                        SemanticMeasure {
                            synonyms: Some(vec!["revenue".into()]),
                            ..measure("orders", "sum_amount", Aggregation::Sum, Some("amount"))
                        },
                    ],
                ),
            ],
        }
    }

    /// `orders.customer_id` references `customers.id` at 95%.
    fn relationships() -> Vec<Relationship> {
        let schema = SchemaId::new(SourceId::new("files"), "main");
        vec![Relationship {
            from: Endpoint {
                table: schema.table("orders"),
                column: "customer_id".into(),
            },
            to: Endpoint {
                table: schema.table("customers"),
                column: "id".into(),
            },
            confidence: 95,
            cardinality: Cardinality::ManyToOne,
            signals: Signals {
                value_overlap: 1.0,
                name_similarity: 1.0,
                type_match: 1.0,
                cardinality_shape: 0.5,
            },
            kind: RelationshipKind::Inferred,
            provenance: Provenance::Inference,
            observed_at: std::time::SystemTime::UNIX_EPOCH,
        }]
    }

    fn grade_text(text: &str) -> SuiteReport {
        match parse_cases(text) {
            Ok(cases) => grade(&cases, &relationships(), &model()),
            Err(error) => panic!("cases do not parse: {error}"),
        }
    }

    /// The single result of grading the one case of `case`.
    fn grade_one(case: &str) -> CaseResult {
        let report = grade_text(&format!("[{case}]"));
        match report.results.as_slice() {
            [result] => result.clone(),
            results => panic!("expected one result, got {results:?}"),
        }
    }

    fn failure(case: &str) -> String {
        let result = grade_one(case);
        assert_eq!(result.outcome, Outcome::Fail, "{result:?}");
        assert!(!result.detail.is_empty());
        result.detail
    }

    fn parse_error(text: &str) -> String {
        match parse_cases(text) {
            Ok(cases) => panic!("parsed: {cases:?}"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn a_passing_case_of_each_kind_passes_with_an_empty_detail() {
        let report = grade_text(
            r#"[
              {"id": "r1", "kind": "relationship", "describe": "orders to customers",
               "edge": "orders.customer_id->customers.id", "minConfidence": 90},
              {"id": "r2", "kind": "relationship",
               "edge": "customers.id->orders.customer_id", "absent": true},
              {"id": "e1", "kind": "entity", "entity": "Order", "table": "orders",
               "measures": ["sum_amount", "orders_count"], "dimensions": ["status"]},
              {"id": "e2", "kind": "entity", "entity": "Customer", "table": ""},
              {"id": "m1", "kind": "metric",
               "metric": {"metric": "sum_amount", "dimensions": ["region"]}},
              {"id": "m2", "kind": "metric", "metric": {"metric": "orders_count"}},
              {"id": "m3", "kind": "metric",
               "metric": {"metric": "customers_count", "dimensions": ["status"]},
               "expectRefusal": true},
              {"id": "t1", "kind": "term", "term": "revenue", "resolvesTo": "sum_amount"},
              {"id": "t2", "kind": "term", "term": "Regions", "resolvesTo": "customers.region"},
              {"id": "t3", "kind": "term", "term": "customer", "resolvesTo": "customers"}
            ]"#,
        );
        for result in &report.results {
            assert_eq!(result.outcome, Outcome::Pass, "{result:?}");
            assert_eq!(result.detail, "");
        }
        let ids: Vec<&str> = report.results.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["r1", "r2", "e1", "e2", "m1", "m2", "m3", "t1", "t2", "t3"]
        );
        assert_eq!((report.passed, report.failed, report.errored), (10, 0, 0));
    }

    #[test]
    fn an_absent_edge_that_is_inferred_fails() {
        assert_eq!(
            failure(
                r#"{"id": "x", "kind": "relationship",
                    "edge": "orders.customer_id->customers.id", "absent": true}"#
            ),
            "edge was inferred at 95% but must be absent"
        );
    }

    #[test]
    fn a_confidence_below_min_confidence_fails() {
        assert_eq!(
            failure(
                r#"{"id": "x", "kind": "relationship",
                    "edge": "orders.customer_id->customers.id", "minConfidence": 101}"#
            ),
            "confidence 95% below floor 101%"
        );
        assert_eq!(
            failure(
                r#"{"id": "x", "kind": "relationship",
                    "edge": "orders.customer_id->customers.id", "minConfidence": 95.5}"#
            ),
            "confidence 95% below floor 95.5%"
        );
        assert_eq!(
            failure(
                r#"{"id": "x", "kind": "relationship",
                    "edge": "orders.customer_id->customers.id", "minConfidence": 96.0}"#
            ),
            "confidence 95% below floor 96%"
        );
    }

    #[test]
    fn a_missing_edge_fails_listing_the_edges_of_its_table() {
        assert_eq!(
            failure(r#"{"id": "x", "kind": "relationship", "edge": "orders.store_id->stores.id"}"#),
            "edge not inferred (found: orders.customer_id->customers.id)"
        );
        assert_eq!(
            failure(r#"{"id": "x", "kind": "relationship", "edge": "stores.owner_id->owners.id"}"#),
            "edge not inferred"
        );
    }

    #[test]
    fn an_absent_case_without_an_edge_passes_as_in_the_oracle() {
        let result = grade_one(r#"{"id": "x", "kind": "relationship", "absent": true}"#);
        assert_eq!(result.outcome, Outcome::Pass);
    }

    #[test]
    fn an_entity_with_a_missing_measure_fails() {
        assert_eq!(
            failure(
                r#"{"id": "x", "kind": "entity", "entity": "Order", "measures": ["net_amount", "sum_amount"]}"#
            ),
            "missing measure net_amount (have: orders_count, sum_amount)"
        );
    }

    #[test]
    fn an_entity_with_a_differing_table_fails() {
        assert_eq!(
            failure(r#"{"id": "x", "kind": "entity", "entity": "Order", "table": "sales"}"#),
            "table orders, expected sales"
        );
    }

    #[test]
    fn every_entity_problem_is_joined_by_a_semicolon() {
        assert_eq!(
            failure(
                r#"{"id": "x", "kind": "entity", "entity": "Customer", "table": "clients",
                    "measures": ["lifetime_value"], "dimensions": ["segment", "region", "tier"]}"#
            ),
            "table customers, expected clients; \
             missing measure lifetime_value (have: customers_count); \
             missing dimension segment (have: region); \
             missing dimension tier (have: region)"
        );
    }

    #[test]
    fn an_entity_that_is_not_derived_fails_listing_the_entities() {
        assert_eq!(
            failure(r#"{"id": "x", "kind": "entity", "entity": "Store"}"#),
            "entity not derived (have: Customer, Order)"
        );
        assert_eq!(
            failure(r#"{"id": "x", "kind": "entity"}"#),
            "entity not derived (have: Customer, Order)"
        );
    }

    #[test]
    fn an_expect_refusal_metric_that_compiles_fails_with_its_sql() {
        let detail = failure(
            r#"{"id": "x", "kind": "metric",
                "metric": {"metric": "sum_amount", "dimensions": ["region"]},
                "expectRefusal": true}"#,
        );
        assert!(
            detail.starts_with("compiled but should have been refused:\n    SELECT "),
            "{detail}"
        );
    }

    #[test]
    fn a_metric_that_is_refused_fails_with_the_reason() {
        let detail = failure(
            r#"{"id": "x", "kind": "metric",
                "metric": {"metric": "customers_count", "dimensions": ["status"]}}"#,
        );
        assert!(
            detail.starts_with("refused: Cannot use \"status\""),
            "{detail}"
        );
        assert!(
            detail.contains("fan out metric \"customers_count\""),
            "{detail}"
        );
    }

    #[test]
    fn a_term_with_a_wrong_resolves_to_fails() {
        assert_eq!(
            failure(
                r#"{"id": "x", "kind": "term", "term": "revenue", "resolvesTo": "orders.amount"}"#
            ),
            "resolved to sum_amount, expected orders.amount"
        );
    }

    #[test]
    fn a_term_with_no_overlapping_token_fails_with_no_match() {
        assert_eq!(
            failure(r#"{"id": "x", "kind": "term", "term": "warehouse", "resolvesTo": "orders"}"#),
            "no match"
        );
    }

    #[test]
    fn a_term_without_resolves_to_fails_as_in_the_oracle() {
        assert_eq!(
            failure(r#"{"id": "x", "kind": "term", "term": "revenue"}"#),
            "resolved to sum_amount, expected undefined"
        );
    }

    #[test]
    fn an_unknown_kind_fails() {
        assert_eq!(
            failure(r#"{"id": "x", "kind": "dimension", "term": "region"}"#),
            "unknown case kind \"dimension\""
        );
    }

    #[test]
    fn a_grading_error_is_an_error_and_the_other_cases_are_still_graded() {
        let report = grade_text(
            r#"[
              {"id": "no-metric", "kind": "metric", "expectRefusal": true},
              {"id": "no-name", "kind": "metric", "metric": {"dimensions": ["status"]}},
              {"id": "no-edge", "kind": "relationship"},
              {"id": "no-term", "kind": "term", "resolvesTo": "sum_amount"},
              {"id": "fails", "kind": "entity", "entity": "Store"},
              {"id": "passes", "kind": "metric", "metric": {"metric": "sum_amount"}}
            ]"#,
        );
        let outcomes: Vec<(&str, Outcome, &str)> = report
            .results
            .iter()
            .map(|r| (r.id.as_str(), r.outcome, r.detail.as_str()))
            .collect();
        assert_eq!(
            outcomes,
            [
                ("no-metric", Outcome::Error, "metric case has no \"metric\""),
                (
                    "no-name",
                    Outcome::Error,
                    "metric case has no \"metric.metric\""
                ),
                (
                    "no-edge",
                    Outcome::Error,
                    "relationship case has no \"edge\""
                ),
                ("no-term", Outcome::Error, "term case has no \"term\""),
                (
                    "fails",
                    Outcome::Fail,
                    "entity not derived (have: Customer, Order)"
                ),
                ("passes", Outcome::Pass, ""),
            ]
        );
        assert_eq!((report.passed, report.failed, report.errored), (1, 1, 4));
    }

    #[test]
    fn parse_cases_reads_camel_case_fields_and_ignores_unknown_ones() {
        let cases = match parse_cases(
            r#"[{"id": "m", "kind": "metric", "describe": "text", "extra": [1],
                 "metric": {"metric": "sum_amount", "dimensions": ["region"], "filters": []},
                 "expectRefusal": false, "minConfidence": 80, "resolvesTo": "a.b"}]"#,
        ) {
            Ok(cases) => cases,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(
            cases,
            [EngineCase {
                id: "m".into(),
                kind: "metric".into(),
                metric: Some(MetricCase {
                    metric: Some("sum_amount".into()),
                    dimensions: Some(vec!["region".into()]),
                }),
                expect_refusal: Some(false),
                min_confidence: Some(80.0),
                resolves_to: Some("a.b".into()),
                ..EngineCase::default()
            }]
        );
        assert_eq!(parse_cases("[]").ok(), Some(Vec::new()));
    }

    #[test]
    fn parse_cases_rejects_invalid_json() {
        let message = parse_error("[{\"id\": \"x\", \"kind\": ");
        assert!(
            message.starts_with("invalid configuration `$`: invalid JSON:"),
            "{message}"
        );
        assert!(parse_error("").contains("invalid JSON"));
    }

    #[test]
    fn parse_cases_rejects_a_value_that_is_not_an_array() {
        for text in [
            r#"{"cases": []}"#,
            r#"{"id": "x", "kind": "term"}"#,
            "null",
            "\"cases\"",
        ] {
            assert_eq!(
                parse_error(text),
                "invalid configuration `$`: expected an array of cases",
                "{text}"
            );
        }
    }

    #[test]
    fn parse_cases_rejects_an_entry_without_an_id_or_a_kind() {
        let message = parse_error(r#"[{"id": "a", "kind": "term"}, {"kind": "term"}]"#);
        assert!(
            message.starts_with("invalid configuration `$[1]`"),
            "{message}"
        );
        assert!(message.contains("missing field `id`"), "{message}");

        let message = parse_error(r#"[{"id": "a"}]"#);
        assert!(
            message.starts_with("invalid configuration `$[0]`"),
            "{message}"
        );
        assert!(message.contains("missing field `kind`"), "{message}");

        let message = parse_error(r#"[{"id": 7, "kind": "term"}]"#);
        assert!(
            message.starts_with("invalid configuration `$[0]`"),
            "{message}"
        );
    }

    #[test]
    fn parse_cases_rejects_an_entry_that_is_not_an_object() {
        assert_eq!(
            parse_error(r#"[{"id": "a", "kind": "term"}, "b"]"#),
            "invalid configuration `$[1]`: expected a case object"
        );
    }

    fn report(passed: usize, failed: usize, errored: usize) -> SuiteReport {
        let result = |outcome| CaseResult {
            id: "x".into(),
            outcome,
            detail: String::new(),
        };
        let mut results = Vec::new();
        results.extend(std::iter::repeat_n(result(Outcome::Pass), passed));
        results.extend(std::iter::repeat_n(result(Outcome::Fail), failed));
        results.extend(std::iter::repeat_n(result(Outcome::Error), errored));
        SuiteReport {
            results,
            passed,
            failed,
            errored,
        }
    }

    #[test]
    fn summary_line_when_every_case_passes() {
        assert_eq!(
            summary_line(&report(18, 0, 0)),
            "engine: 18/18 passed (100.0%)"
        );
        assert_eq!(summary_line(&report(0, 0, 0)), "engine: 0/0 passed (0.0%)");
    }

    #[test]
    fn summary_line_with_failures() {
        assert_eq!(
            summary_line(&report(2, 1, 0)),
            "engine: 2/3 passed (66.7%), 1 failed"
        );
        assert_eq!(
            summary_line(&report(0, 4, 0)),
            "engine: 0/4 passed (0.0%), 4 failed"
        );
    }

    #[test]
    fn summary_line_with_errors() {
        assert_eq!(
            summary_line(&report(1, 1, 1)),
            "engine: 1/3 passed (33.3%), 1 failed, 1 errored"
        );
        assert_eq!(
            summary_line(&report(24, 0, 1)),
            "engine: 24/25 passed (96.0%), 1 errored"
        );
    }

    #[test]
    fn to_fixed_one_rounds_a_tie_up_as_javascript_does() {
        // JavaScript: (0.25).toFixed(1) is "0.3", (1/8 * 100).toFixed(1) is
        // "12.5" and (0.35).toFixed(1) is "0.3", 0.35 being just below.
        assert_eq!(to_fixed_one(0.25), "0.3");
        assert_eq!(to_fixed_one(12.5), "12.5");
        assert_eq!(to_fixed_one(0.35), "0.3");
        assert_eq!(to_fixed_one(99.96), "100.0");
        assert_eq!(to_fixed_one(0.0), "0.0");
    }
}
