//! The metric compiler: a defined measure, grouped by dimensions and filtered,
//! compiled deterministically to one SQL query over the semantic layer.
//!
//! A port of the TypeScript implementation's
//! `src/core/discovery/compile-metric.ts`.
//! The scope is a single fact table, the table of the measure, joined to other
//! tables only through one many-to-one hop each.
//! A request that would fan the measure out, that could join a table through
//! more than one key, or that names something the model does not have is
//! [`CompileResult::Refused`] with a reason, and never compiled.
//!
//! The query names tables by their bare quoted name, such as `"users"`, as the
//! oracle does.
//! The oracle finally runs its `isReadOnlyQuery` check on the SQL it built and
//! refuses the metric when it fails; that branch is not ported.
//! The check is a keyword scan that splits the text on every `;` and strips
//! `--` and `/* */` comments even inside quotes, so it fails the SQL of a metric
//! whose quoted identifier or string literal holds a `;`, such as a filter on
//! `'a; drop'`, which this compiler compiles.
//! Every identifier is quoted and every literal escaped, so the compiled SQL is
//! always one SELECT, and the connector that runs it refuses any statement that
//! is not read-only with its own engine's judgment.
//! That the compiled SQL is a read-only query the DuckDB connector accepts and
//! runs is proven by `crates/noetaxis-core/tests/duckdb_metric.rs`.

use super::relationships::Relationship;
use super::semantic::{Aggregation, SemanticMeasure, SemanticModel};
use super::sql::quote_ident;

/// The comparison operators a filter may use.
const ALLOWED_OPERATORS: [&str; 6] = ["=", "!=", "<", "<=", ">", ">="];

/// A metric to compile: a measure name, the dimensions to group it by and the
/// filters to restrict it with.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MetricRequest {
    /// The measure name.
    pub metric: String,
    /// The dimension names, in grouping order.
    pub dimensions: Vec<String>,
    /// The filters, joined with `AND`.
    pub filters: Vec<MetricFilter>,
}

/// One filter of a [`MetricRequest`]: `column op value`.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricFilter {
    /// A dimension name, a dimension column or a measure column.
    pub column: String,
    /// The operator; only `=`, `!=`, `<`, `<=`, `>` and `>=` compile.
    pub op: String,
    /// The value compared with.
    pub value: FilterValue,
}

/// The value of a [`MetricFilter`].
#[derive(Debug, Clone, PartialEq)]
pub enum FilterValue {
    /// A string, written as a single-quoted SQL literal with every single quote
    /// doubled.
    Text(String),
    /// An integer, written in decimal.
    Integer(i64),
    /// A number, written as JavaScript's `String(number)` writes it, so an
    /// integral value has no fraction.
    Float(f64),
}

/// The outcome of [`compile_metric`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileResult {
    /// The request compiled to one read-only query.
    Compiled {
        /// The query.
        sql: String,
    },
    /// The request was refused, and no SQL was produced.
    Refused {
        /// Why, in the oracle's words.
        reason: String,
    },
}

/// A column of a table, by bare names.
struct Located<'a> {
    table: &'a str,
    column: &'a str,
}

/// The table and measure named `metric`, in model order.
fn find_measure<'a>(
    model: &'a SemanticModel,
    metric: &str,
) -> Option<(&'a str, &'a SemanticMeasure)> {
    model.entities.iter().find_map(|entity| {
        entity
            .measures
            .iter()
            .find(|measure| measure.name == metric)
            .map(|measure| (entity.table.as_str(), measure))
    })
}

/// The column of the dimension named `name`, in model order.
fn find_dimension<'a>(model: &'a SemanticModel, name: &str) -> Option<Located<'a>> {
    model.entities.iter().find_map(|entity| {
        entity
            .dimensions
            .iter()
            .find(|dimension| dimension.name == name)
            .map(|dimension| Located {
                table: &entity.table,
                column: &dimension.column,
            })
    })
}

/// The column a filter names: a dimension by name or column in model order,
/// then a measure column in model order.
fn find_column<'a>(model: &'a SemanticModel, name: &str) -> Option<Located<'a>> {
    let dimension = model.entities.iter().find_map(|entity| {
        entity
            .dimensions
            .iter()
            .find(|dimension| dimension.name == name || dimension.column == name)
            .map(|dimension| Located {
                table: &entity.table,
                column: &dimension.column,
            })
    });
    dimension.or_else(|| {
        model.entities.iter().find_map(|entity| {
            entity
                .measures
                .iter()
                .find(|measure| measure.column.as_deref() == Some(name))
                .and_then(|measure| measure.column.as_deref())
                .filter(|column| !column.is_empty())
                .map(|column| Located {
                    table: &entity.table,
                    column,
                })
        })
    })
}

/// Every measure name of the model joined with `, `, or `(none)`.
fn measure_names(model: &SemanticModel) -> String {
    or_none(
        model
            .entities
            .iter()
            .flat_map(|entity| entity.measures.iter().map(|measure| measure.name.as_str()))
            .collect(),
    )
}

/// Every dimension name of the model joined with `, `, or `(none)`.
fn dimension_names(model: &SemanticModel) -> String {
    or_none(
        model
            .entities
            .iter()
            .flat_map(|entity| {
                entity
                    .dimensions
                    .iter()
                    .map(|dimension| dimension.name.as_str())
            })
            .collect(),
    )
}

fn or_none(names: Vec<&str>) -> String {
    if names.is_empty() {
        "(none)".to_string()
    } else {
        names.join(", ")
    }
}

/// `value` as a SQL literal.
fn literal(value: &FilterValue) -> String {
    match value {
        FilterValue::Text(text) => format!("'{}'", text.replace('\'', "''")),
        FilterValue::Integer(integer) => integer.to_string(),
        FilterValue::Float(number) => js_number(*number),
    }
}

/// `number` as JavaScript's `String(number)` writes it: the shortest digits
/// that read back as `number`, in plain notation when the decimal exponent is
/// from -7 to 20 and in exponent notation such as `1e+21` otherwise.
pub(super) fn js_number(number: f64) -> String {
    if number.is_nan() {
        return "NaN".to_string();
    }
    if number.is_infinite() {
        return if number > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        }
        .to_string();
    }
    if number == 0.0 {
        return "0".to_string();
    }
    let sign = if number < 0.0 { "-" } else { "" };
    // Rust's exponent form has the shortest round-trip digits, as
    // `d.ddddde<exponent>`.
    let scientific = format!("{:e}", number.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let exponent: i64 = exponent.parse().unwrap_or(0);
    // The position of the decimal point relative to the first digit.
    let point = exponent + 1;
    let length = digits.len() as i64;

    let body = if length <= point && point <= 21 {
        let zeros = "0".repeat((point - length) as usize);
        format!("{digits}{zeros}")
    } else if 0 < point && point <= 21 {
        match digits.split_at_checked(point as usize) {
            Some((whole, fraction)) => format!("{whole}.{fraction}"),
            None => digits,
        }
    } else if -6 < point && point <= 0 {
        let zeros = "0".repeat((-point) as usize);
        format!("0.{zeros}{digits}")
    } else {
        let exponent_sign = if point - 1 < 0 { "-" } else { "+" };
        let magnitude = (point - 1).abs();
        match digits.split_at_checked(1) {
            Some((first, rest)) if !rest.is_empty() => {
                format!("{first}.{rest}e{exponent_sign}{magnitude}")
            }
            _ => format!("{digits}e{exponent_sign}{magnitude}"),
        }
    };
    format!("{sign}{body}")
}

/// The joins of a query on the fact table `base`, in the order they were
/// first needed.
struct Joins<'a> {
    base: &'a str,
    metric: &'a str,
    relationships: &'a [Relationship],
    clauses: Vec<(&'a str, String)>,
}

impl<'a> Joins<'a> {
    /// Makes `target` reachable from the fact table through one many-to-one
    /// hop, adding its join once, or returns why the dimension or filter `what`
    /// on it cannot be used.
    fn ensure(&mut self, target: &'a str, what: &str) -> Result<(), String> {
        let base = self.base;
        if target == base || self.clauses.iter().any(|(table, _)| *table == target) {
            return Ok(());
        }
        let forward: Vec<&Relationship> = self
            .relationships
            .iter()
            .filter(|r| r.from.table.name() == base && r.to.table.name() == target)
            .collect();
        // More than one key into the same table, such as a billing and a
        // shipping region, makes the grouping ambiguous: picking one would answer
        // a question the user did not ask.
        match forward.as_slice() {
            [edge] => {
                self.clauses.push((
                    target,
                    format!(
                        "JOIN {} ON {}.{} = {}.{}",
                        quote_ident(target),
                        quote_ident(base),
                        quote_ident(&edge.from.column),
                        quote_ident(target),
                        quote_ident(&edge.to.column)
                    ),
                ));
                Ok(())
            }
            [] => {
                let reverse = self
                    .relationships
                    .iter()
                    .any(|r| r.from.table.name() == target && r.to.table.name() == base);
                if reverse {
                    Err(format!(
                        "Cannot use \"{what}\": joining {target} to {base} is one-to-many and would fan out metric \"{}\". Use a metric defined on {target} instead.",
                        self.metric
                    ))
                } else {
                    Err(format!(
                        "\"{what}\" on {target} is not joinable to {base} in one hop."
                    ))
                }
            }
            several => {
                let keys: Vec<String> = several
                    .iter()
                    .map(|r| format!("{base}.{}", r.from.column))
                    .collect();
                Err(format!(
                    "Cannot use \"{what}\": {base} joins {target} through more than one key ({}), so this grouping is ambiguous. Write the SQL directly and pick the one you mean.",
                    keys.join(" or ")
                ))
            }
        }
    }
}

/// Compiles `request` against `model` and `relationships` to one SQL query:
///
/// `SELECT <dimension> AS "<name>", ..., COUNT(*) | SUM("<table>"."<column>") AS
/// "<metric>" FROM "<table>" [JOIN ...] [WHERE <filter> AND ...]
/// [GROUP BY <dimensions> ORDER BY <dimensions>]`
///
/// The measure is looked up by name in model order and its table is the fact
/// table.
/// Each dimension is looked up by name, and each filter column among the
/// dimensions by name or column, then among the measure columns.
/// A dimension or filter on another table joins it when exactly one
/// relationship goes from the fact table to it; two or more are ambiguous, and
/// one from it to the fact table only would fan the measure out.
/// Dimensions are handled before filters, and the first problem met is the
/// refusal.
pub fn compile_metric(
    model: &SemanticModel,
    relationships: &[Relationship],
    request: &MetricRequest,
) -> CompileResult {
    match compile(model, relationships, request) {
        Ok(sql) => CompileResult::Compiled { sql },
        Err(reason) => CompileResult::Refused { reason },
    }
}

fn compile(
    model: &SemanticModel,
    relationships: &[Relationship],
    request: &MetricRequest,
) -> Result<String, String> {
    let Some((base, measure)) = find_measure(model, &request.metric) else {
        return Err(format!(
            "Unknown metric \"{}\". Available: {}",
            request.metric,
            measure_names(model)
        ));
    };
    let mut joins = Joins {
        base,
        metric: &request.metric,
        relationships,
        clauses: Vec::new(),
    };

    let mut expressions = Vec::new();
    let mut selects = Vec::new();
    for name in &request.dimensions {
        let Some(dimension) = find_dimension(model, name) else {
            return Err(format!(
                "Unknown dimension \"{name}\". Available: {}",
                dimension_names(model)
            ));
        };
        joins.ensure(dimension.table, name)?;
        let expression = format!(
            "{}.{}",
            quote_ident(dimension.table),
            quote_ident(dimension.column)
        );
        selects.push(format!("{expression} AS {}", quote_ident(name)));
        expressions.push(expression);
    }

    let mut conditions = Vec::new();
    for filter in &request.filters {
        if !ALLOWED_OPERATORS.contains(&filter.op.as_str()) {
            return Err(format!("Unsupported filter operator \"{}\".", filter.op));
        }
        let Some(column) = find_column(model, &filter.column) else {
            return Err(format!("Unknown filter column \"{}\".", filter.column));
        };
        joins.ensure(column.table, &filter.column)?;
        conditions.push(format!(
            "{}.{} {} {}",
            quote_ident(column.table),
            quote_ident(column.column),
            filter.op,
            literal(&filter.value)
        ));
    }

    let aggregate = match measure.agg {
        Aggregation::Count => "COUNT(*)".to_string(),
        Aggregation::Sum => format!(
            "SUM({}.{})",
            quote_ident(base),
            quote_ident(measure.column.as_deref().unwrap_or_default())
        ),
    };
    selects.push(format!("{aggregate} AS {}", quote_ident(&request.metric)));

    let mut sql = format!("SELECT {} FROM {}", selects.join(", "), quote_ident(base));
    for (_, clause) in &joins.clauses {
        sql.push(' ');
        sql.push_str(clause);
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    if !expressions.is_empty() {
        let grouping = expressions.join(", ");
        sql.push_str(&format!(" GROUP BY {grouping} ORDER BY {grouping}"));
    }
    Ok(sql)
}

#[cfg(test)]
mod tests {
    use super::super::relationships::{Cardinality, Endpoint, Provenance, RelationshipKind};
    use super::super::semantic::{DimensionKind, SemanticDimension, SemanticEntity};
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

    /// The oracle's `MODEL` of `test/compile-metric.test.ts`.
    fn model() -> SemanticModel {
        SemanticModel {
            entities: vec![
                entity(
                    "User",
                    "users",
                    vec![SemanticDimension {
                        values: Some(vec!["free".into(), "paid".into()]),
                        ..dimension("plan")
                    }],
                    vec![measure("users", "users_count", Aggregation::Count, None)],
                ),
                entity(
                    "Payment",
                    "payments",
                    vec![dimension("method")],
                    vec![
                        measure("payments", "payments_count", Aggregation::Count, None),
                        measure("payments", "sum_amount", Aggregation::Sum, Some("amount")),
                    ],
                ),
            ],
        }
    }

    fn edge(from: (&str, &str), to: (&str, &str)) -> Relationship {
        let schema = SchemaId::new(SourceId::new("files"), "main");
        Relationship {
            from: Endpoint {
                table: schema.table(from.0),
                column: from.1.into(),
            },
            to: Endpoint {
                table: schema.table(to.0),
                column: to.1.into(),
            },
            confidence: 100,
            cardinality: Cardinality::ManyToOne,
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

    /// The oracle's `RELS`: `payments.user_id` references `users.id`.
    fn relationships() -> Vec<Relationship> {
        vec![edge(("payments", "user_id"), ("users", "id"))]
    }

    fn request(metric: &str, dimensions: &[&str], filters: Vec<MetricFilter>) -> MetricRequest {
        MetricRequest {
            metric: metric.into(),
            dimensions: dimensions.iter().map(|d| (*d).to_string()).collect(),
            filters,
        }
    }

    fn filter(column: &str, op: &str, value: FilterValue) -> MetricFilter {
        MetricFilter {
            column: column.into(),
            op: op.into(),
            value,
        }
    }

    fn text(value: &str) -> FilterValue {
        FilterValue::Text(value.into())
    }

    fn sql(
        model: &SemanticModel,
        relationships: &[Relationship],
        request: &MetricRequest,
    ) -> String {
        match compile_metric(model, relationships, request) {
            CompileResult::Compiled { sql } => sql,
            CompileResult::Refused { reason } => panic!("refused: {reason}"),
        }
    }

    fn reason(
        model: &SemanticModel,
        relationships: &[Relationship],
        request: &MetricRequest,
    ) -> String {
        match compile_metric(model, relationships, request) {
            CompileResult::Compiled { sql } => panic!("compiled: {sql}"),
            CompileResult::Refused { reason } => reason,
        }
    }

    /// Oracle: "compiles a bare aggregate metric".
    #[test]
    fn compiles_a_bare_aggregate_metric() {
        assert_eq!(
            sql(
                &model(),
                &relationships(),
                &request("sum_amount", &[], Vec::new())
            ),
            r#"SELECT SUM("payments"."amount") AS "sum_amount" FROM "payments""#
        );
    }

    /// Oracle: "groups by a dimension on a many-to-one parent (guarded join)".
    #[test]
    fn groups_by_a_dimension_on_a_many_to_one_parent_guarded_join() {
        let sql = sql(
            &model(),
            &relationships(),
            &request("sum_amount", &["plan"], Vec::new()),
        );
        assert!(sql.contains(r#"JOIN "users" ON "payments"."user_id" = "users"."id""#));
        assert!(sql.contains(r#""users"."plan" AS "plan""#));
        assert!(sql.contains(r#"GROUP BY "users"."plan""#));
        assert_eq!(
            sql,
            r#"SELECT "users"."plan" AS "plan", SUM("payments"."amount") AS "sum_amount" FROM "payments" JOIN "users" ON "payments"."user_id" = "users"."id" GROUP BY "users"."plan" ORDER BY "users"."plan""#
        );
    }

    /// Oracle: "refuses a grouping that would fan out the measure".
    #[test]
    fn refuses_a_grouping_that_would_fan_out_the_measure() {
        let reason = reason(
            &model(),
            &relationships(),
            &request("users_count", &["method"], Vec::new()),
        );
        assert!(reason.to_lowercase().contains("fan out"));
        assert_eq!(
            reason,
            "Cannot use \"method\": joining payments to users is one-to-many and would fan out metric \"users_count\". Use a metric defined on payments instead."
        );
    }

    /// Oracle: "rejects an unknown metric".
    #[test]
    fn rejects_an_unknown_metric() {
        let refused = reason(
            &model(),
            &relationships(),
            &request("nope", &[], Vec::new()),
        );
        assert!(refused.contains("Unknown metric"));
        assert_eq!(
            refused,
            "Unknown metric \"nope\". Available: users_count, payments_count, sum_amount"
        );
        let empty = SemanticModel::default();
        assert_eq!(
            reason(&empty, &[], &request("nope", &[], Vec::new())),
            "Unknown metric \"nope\". Available: (none)"
        );
    }

    /// Oracle: "applies a filter as a WHERE clause with a guarded join".
    #[test]
    fn applies_a_filter_as_a_where_clause_with_a_guarded_join() {
        let sql = sql(
            &model(),
            &relationships(),
            &request("sum_amount", &[], vec![filter("plan", "=", text("paid"))]),
        );
        assert!(sql.contains(r#"JOIN "users""#));
        assert!(sql.contains(r#"WHERE "users"."plan" = 'paid'"#));
        assert_eq!(
            sql,
            r#"SELECT SUM("payments"."amount") AS "sum_amount" FROM "payments" JOIN "users" ON "payments"."user_id" = "users"."id" WHERE "users"."plan" = 'paid'"#
        );
    }

    /// Oracle: "resolves a numeric filter on a measure column".
    #[test]
    fn resolves_a_numeric_filter_on_a_measure_column() {
        let sql = sql(
            &model(),
            &relationships(),
            &request(
                "payments_count",
                &[],
                vec![filter("amount", ">", FilterValue::Integer(100))],
            ),
        );
        assert!(sql.contains(r#"WHERE "payments"."amount" > 100"#));
        assert_eq!(
            sql,
            r#"SELECT COUNT(*) AS "payments_count" FROM "payments" WHERE "payments"."amount" > 100"#
        );
    }

    /// Oracle: "escapes string filter values".
    #[test]
    fn escapes_string_filter_values() {
        let sql = sql(
            &model(),
            &relationships(),
            &request(
                "payments_count",
                &[],
                vec![filter("method", "=", text("o'brien"))],
            ),
        );
        assert!(sql.contains("= 'o''brien'"));
    }

    #[test]
    fn identifiers_are_quoted_with_embedded_quotes_doubled() {
        let model = SemanticModel {
            entities: vec![entity(
                "Odd",
                "od\"d",
                vec![dimension("pl\"an")],
                vec![measure("od\"d", "sum_a\"b", Aggregation::Sum, Some("a\"b"))],
            )],
        };
        assert_eq!(
            sql(&model, &[], &request("sum_a\"b", &["pl\"an"], Vec::new())),
            r#"SELECT "od""d"."pl""an" AS "pl""an", SUM("od""d"."a""b") AS "sum_a""b" FROM "od""d" GROUP BY "od""d"."pl""an" ORDER BY "od""d"."pl""an""#
        );
    }

    /// A `;` inside a quoted identifier or a string literal is part of one
    /// SELECT, so the metric compiles; the oracle's final `isReadOnlyQuery`,
    /// which splits on every `;`, refuses both requests.
    #[test]
    fn a_semicolon_inside_an_identifier_or_a_literal_still_compiles() {
        let model = SemanticModel {
            entities: vec![entity(
                "Odd",
                "odd",
                vec![dimension("a;b")],
                vec![measure("odd", "odd_count", Aggregation::Count, None)],
            )],
        };
        assert_eq!(
            sql(&model, &[], &request("odd_count", &["a;b"], Vec::new())),
            r#"SELECT "odd"."a;b" AS "a;b", COUNT(*) AS "odd_count" FROM "odd" GROUP BY "odd"."a;b" ORDER BY "odd"."a;b""#
        );
        assert_eq!(
            sql(
                &model,
                &[],
                &request("odd_count", &[], vec![filter("a;b", "=", text("a; drop"))])
            ),
            r#"SELECT COUNT(*) AS "odd_count" FROM "odd" WHERE "odd"."a;b" = 'a; drop'"#
        );
    }

    #[test]
    fn dimensions_and_filters_combine_and_each_table_is_joined_once() {
        let sql = sql(
            &model(),
            &relationships(),
            &request(
                "sum_amount",
                &["method", "plan"],
                vec![
                    filter("plan", "!=", text("free")),
                    filter("amount", ">=", FilterValue::Float(2.5)),
                ],
            ),
        );
        assert_eq!(
            sql,
            r#"SELECT "payments"."method" AS "method", "users"."plan" AS "plan", SUM("payments"."amount") AS "sum_amount" FROM "payments" JOIN "users" ON "payments"."user_id" = "users"."id" WHERE "users"."plan" != 'free' AND "payments"."amount" >= 2.5 GROUP BY "payments"."method", "users"."plan" ORDER BY "payments"."method", "users"."plan""#
        );
    }

    /// `orders` reaches `regions` through a billing and a shipping key.
    fn regions() -> (SemanticModel, Vec<Relationship>) {
        let model = SemanticModel {
            entities: vec![
                entity(
                    "Order",
                    "orders",
                    Vec::new(),
                    vec![measure("orders", "orders_count", Aggregation::Count, None)],
                ),
                entity(
                    "Region",
                    "regions",
                    vec![dimension("country")],
                    vec![measure(
                        "regions",
                        "regions_count",
                        Aggregation::Count,
                        None,
                    )],
                ),
            ],
        };
        let relationships = vec![
            edge(("orders", "billing_region_id"), ("regions", "id")),
            edge(("orders", "shipping_region_id"), ("regions", "id")),
        ];
        (model, relationships)
    }

    #[test]
    fn refuses_a_dimension_reached_through_two_keys_naming_both() {
        let (model, relationships) = regions();
        let expected = "Cannot use \"country\": orders joins regions through more than one key (orders.billing_region_id or orders.shipping_region_id), so this grouping is ambiguous. Write the SQL directly and pick the one you mean.";
        assert_eq!(
            reason(
                &model,
                &relationships,
                &request("orders_count", &["country"], Vec::new())
            ),
            expected
        );
        assert_eq!(
            reason(
                &model,
                &relationships,
                &request(
                    "orders_count",
                    &[],
                    vec![filter("country", "=", text("US"))]
                )
            ),
            expected
        );
        // On the table itself no join is needed.
        assert_eq!(
            sql(
                &model,
                &relationships,
                &request("regions_count", &["country"], Vec::new())
            ),
            r#"SELECT "regions"."country" AS "country", COUNT(*) AS "regions_count" FROM "regions" GROUP BY "regions"."country" ORDER BY "regions"."country""#
        );
    }

    #[test]
    fn refuses_an_unknown_dimension() {
        assert_eq!(
            reason(
                &model(),
                &relationships(),
                &request("sum_amount", &["country"], Vec::new())
            ),
            "Unknown dimension \"country\". Available: plan, method"
        );
        let bare = SemanticModel {
            entities: vec![entity(
                "User",
                "users",
                Vec::new(),
                vec![measure("users", "users_count", Aggregation::Count, None)],
            )],
        };
        assert_eq!(
            reason(&bare, &[], &request("users_count", &["plan"], Vec::new())),
            "Unknown dimension \"plan\". Available: (none)"
        );
    }

    #[test]
    fn refuses_an_unsupported_operator() {
        for op in ["LIKE", "<>", "== 1 OR 1", ""] {
            assert_eq!(
                reason(
                    &model(),
                    &relationships(),
                    &request("sum_amount", &[], vec![filter("plan", op, text("paid"))])
                ),
                format!("Unsupported filter operator \"{op}\".")
            );
        }
        // The operator is checked before the column.
        assert_eq!(
            reason(
                &model(),
                &relationships(),
                &request("sum_amount", &[], vec![filter("nope", "LIKE", text("x"))])
            ),
            "Unsupported filter operator \"LIKE\"."
        );
    }

    #[test]
    fn refuses_an_unknown_filter_column() {
        assert_eq!(
            reason(
                &model(),
                &relationships(),
                &request("sum_amount", &[], vec![filter("country", "=", text("US"))])
            ),
            "Unknown filter column \"country\"."
        );
    }

    #[test]
    fn refuses_a_table_not_joinable_in_one_hop() {
        assert_eq!(
            reason(&model(), &[], &request("sum_amount", &["plan"], Vec::new())),
            "\"plan\" on users is not joinable to payments in one hop."
        );
        assert_eq!(
            reason(
                &model(),
                &[],
                &request("sum_amount", &[], vec![filter("plan", "=", text("paid"))])
            ),
            "\"plan\" on users is not joinable to payments in one hop."
        );
    }

    #[test]
    fn dimensions_are_checked_before_filters() {
        assert_eq!(
            reason(
                &model(),
                &relationships(),
                &request(
                    "sum_amount",
                    &["nope"],
                    vec![filter("plan", "LIKE", text("x"))]
                )
            ),
            "Unknown dimension \"nope\". Available: plan, method"
        );
    }

    #[test]
    fn numbers_are_written_as_javascript_writes_them() {
        let cases: [(f64, &str); 14] = [
            (100.0, "100"),
            (2.5, "2.5"),
            (-0.0, "0"),
            (-3.25, "-3.25"),
            (0.1, "0.1"),
            (0.000001, "0.000001"),
            (0.0000001, "1e-7"),
            (1.5e-10, "1.5e-10"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e21, "1e+21"),
            (1.25e22, "1.25e+22"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ];
        for (number, expected) in cases {
            assert_eq!(literal(&FilterValue::Float(number)), expected, "{number}");
        }
        assert_eq!(literal(&FilterValue::Integer(-42)), "-42");
        assert_eq!(literal(&text("it's")), "'it''s'");
    }
}
