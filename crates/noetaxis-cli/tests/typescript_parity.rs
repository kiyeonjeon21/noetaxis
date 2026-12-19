//! Parity check: the `noetaxis` binary against the output of the TypeScript
//! oracle, captured once and committed.
//!
//! This is the port of `test/parity/rust-parity.test.ts`, which ran the oracle
//! live.
//! The expected side is the committed folder `tests/fixtures/typescript-final/`,
//! captured from the oracle's own code at commit
//! 01473a87b16403848faa530d65523ca6307c5927 (tag `typescript-final`) and never
//! regenerated; its README says exactly how it was produced.
//! The Rust side is the built binary, run from the repository root with
//! repository-relative paths, so its output holds no machine-specific path.
//!
//! What is compared:
//!
//! - on `fixtures/data/{events,payments,users}.csv`, the tables, columns and
//!   column types of `noetaxis schema` against the tables the oracle's
//!   `loadFolder` loaded, and the rows of six `noetaxis query` statements
//!   against the oracle's rows, both in `data-queries.json`;
//! - on every data file of `fixtures/data`, `evals/dataset` and
//!   `evals/dataset-hard`, the output of `noetaxis profile` against the table
//!   profiles of the oracle's `schema.json` (tables, row counts, column counts
//!   and every column statistic), of `noetaxis discover` against its
//!   `relationships.json` (the relationship keys and, per key, the endpoints,
//!   confidence, cardinality and four signals), and of `noetaxis model` against
//!   its `semantic-model.json`: each entity's name and table in order, its
//!   synonyms, every dimension (name, column, kind, grain, values), every
//!   measure (name, agg, column, grain) and its belongsTo, hasMany and hasOne.
//!
//! `profile`, `discover` and `model` get a dataset's files in the order of the
//! oracle's tables, the order of `tables` in its `schema.json`, so both sides
//! iterate candidates, and break ties, alike.
//! The keys `profile` and `discover` print beyond the oracle's shape
//! (exactness, sample size, observations, relationship kind, provenance and
//! observation time) are checked to hold the values every dataset here must
//! give, all exact, no sample, no observation and every relationship
//! inferred, then removed.
//! JSON numbers are compared as doubles on both sides, as the oracle's
//! `JSON.parse` read them, so `1` and `1.0` are the same number.
//!
//! The only normalizations are the entries of [`INTENDED_DIFFERENCES`], each
//! with what it changes and why.
//! An entry counts a hit only when it really changed or dropped something.
//! Every comparison declares in [`expected_hits`] exactly which entries it
//! must hit, and fails when the set it hit is another one; the test
//! `every_intended_difference_is_expected_by_a_comparison` fails when an entry
//! is expected by no comparison, so no entry can go stale.
//!
//! Dropped from the TypeScript check: the `engine-version` entry and the
//! `select version()` query it normalized.
//! That query compared the DuckDB version each side reported live; a captured
//! version string proves nothing once the oracle cannot run, so neither the
//! query nor its entry is kept.
//!
//! Added for the capture: the `model-association-order` entry.
//! The live check gave the oracle's `buildSemanticModel` the relationships in
//! the Rust order, which fixed the order of the association lists; the captured
//! model was built over the oracle's own relationship order, so each
//! association list is put in the order the Rust relationship order gives,
//! after checking that the captured order is exactly the one the oracle's
//! relationship order gives.
//!
//! How to read a failure: a comparison panics with the dataset, the JSON path
//! of the first difference, both values there and both whole documents.
//! A difference in Rust output is either a regression to fix in the Rust code
//! or a deliberate change; a deliberate one becomes a new entry of
//! [`INTENDED_DIFFERENCES`] with its reason, or a changed expectation here
//! with its reason, never an edit of the captured fixture.
//! A failure that names intended differences means a normalization stopped
//! applying, or started applying, where the comparison declares it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Number, Value};

/// The repository root, the working directory of every run.
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The captured oracle output.
const CAPTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/typescript-final"
);

/// The CSV fixtures of `schema` and `query`, relative to the root.
const FIXTURES: &str = "fixtures/data";

// ---- Intended differences ------------------------------------------------------

/// One normalization or tolerated difference between the two sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Difference {
    SchemaQualifier,
    SchemaIdentifierQuoting,
    SchemaColumnPosition,
    SchemaNullability,
    QueryTextQuoting,
    QueryRealRendering,
    QueryUnorderedRowOrder,
    ProfileGeneratedAt,
    RelationshipOrder,
    ModelAssociationOrder,
    ModelGeneratedAt,
    ProfileTableExactness,
    ProfileColumnExactness,
    ProfileObservations,
    RelationshipKind,
    RelationshipProvenance,
    RelationshipObservedAt,
    DiscoverObservations,
}

/// An entry of the registry: the difference, where it applies, what it
/// changes and why it is intended.
struct IntendedDifference {
    difference: Difference,
    id: &'static str,
    applies_to: &'static str,
    what: &'static str,
    why: &'static str,
}

const INTENDED_DIFFERENCES: [IntendedDifference; 18] = [
    IntendedDifference {
        difference: Difference::SchemaQualifier,
        id: "schema-qualifier",
        applies_to: "discovery (noetaxis schema)",
        what: "Rust names each table with its schema, as \"main\".\"users\"; the oracle names it users. The schema main is dropped.",
        why: "The Rust metadata model is source, schema, table for every connector; the oracle loads files into one flat namespace.",
    },
    IntendedDifference {
        difference: Difference::SchemaIdentifierQuoting,
        id: "schema-identifier-quoting",
        applies_to: "discovery (noetaxis schema)",
        what: "Rust prints table and column names double-quoted, with embedded quotes doubled; the oracle gives plain strings. The quotes are removed.",
        why: "The Rust schema output quotes every identifier so that a space or a dot in a name cannot be read as a separator.",
    },
    IntendedDifference {
        difference: Difference::SchemaColumnPosition,
        id: "schema-column-position",
        applies_to: "discovery (noetaxis schema)",
        what: "Rust prints the 1-based position of each column; the oracle gives the columns in array order. The position is checked against the array index, then dropped.",
        why: "The Rust column metadata carries an explicit ordinal; the oracle's DESCRIBE result is ordered and has none.",
    },
    IntendedDifference {
        difference: Difference::SchemaNullability,
        id: "schema-nullability",
        applies_to: "discovery (noetaxis schema)",
        what: "Rust prints NULL or NOT NULL for each column; the oracle's column info has a name and a type only. The nullability is dropped.",
        why: "The oracle's loadFolder keeps only column_name and column_type from DESCRIBE, so it has nothing to compare it with.",
    },
    IntendedDifference {
        difference: Difference::QueryTextQuoting,
        id: "query-text-quoting",
        applies_to: "query rows (noetaxis query)",
        what: "Rust prints text as a single-quoted SQL string with embedded quotes doubled; the oracle gives JS strings. The quotes are removed.",
        why: "The Rust query output is plain text in which a quoted string, a bare NULL and a bare number must stay distinguishable.",
    },
    IntendedDifference {
        difference: Difference::QueryRealRendering,
        id: "query-real-rendering",
        applies_to: "query rows (noetaxis query)",
        what: "Rust prints an integral DOUBLE with a fraction, as 42.0; the oracle gives the JS number 42. Both are read as the same double.",
        why: "The Rust output marks a real with a fractional part so that it cannot be read as an integer; a JS number has no such mark.",
    },
    IntendedDifference {
        difference: Difference::QueryUnorderedRowOrder,
        id: "query-unordered-row-order",
        applies_to: "query rows without ORDER BY",
        what: "Rows of a query without ORDER BY are sorted on both sides and compared as a multiset.",
        why: "SQL defines no row order without ORDER BY, so the order is not part of the result either engine promises.",
    },
    IntendedDifference {
        difference: Difference::ProfileGeneratedAt,
        id: "profile-generated-at",
        applies_to: "table profiles (noetaxis profile)",
        what: "The oracle's profileTable stamps each table profile with generatedAt, the caller's clock in milliseconds; Rust prints no timestamp. The oracle's generatedAt is checked to be a number, then dropped.",
        why: "A timestamp differs on every run, so the Rust output leaves it out to stay byte-identical across runs (docs/decisions/0010-intelligence-engine-boundary.md).",
    },
    IntendedDifference {
        difference: Difference::RelationshipOrder,
        id: "relationship-order",
        applies_to: "inferred relationships (noetaxis discover)",
        what: "Rust orders relationships by confidence descending, then by key ascending; the oracle orders by confidence only and keeps its map insertion order among equal confidences. The oracle's list is put in the Rust order before the ordered comparison.",
        why: "A documented total order makes the output independent of insertion order inside discovery; the set of relationships and every field of each are unchanged (docs/decisions/0010-intelligence-engine-boundary.md).",
    },
    IntendedDifference {
        difference: Difference::ModelAssociationOrder,
        id: "model-association-order",
        applies_to: "the associations of the semantic model (noetaxis model)",
        what: "The captured model was built over the oracle's relationship order, and each belongsTo, hasMany and hasOne list follows the order of the relationships that produced it. Each captured list is first checked to be exactly what the oracle's relationship order gives, then its names are put in the order the Rust relationship order gives; no name is added or dropped, and the lists are never sorted.",
        why: "The relationship order is the intended difference relationship-order; the live check fed the oracle's buildSemanticModel the Rust order, which a capture cannot do, so the same reordering is applied to its result instead.",
    },
    IntendedDifference {
        difference: Difference::ModelGeneratedAt,
        id: "model-generated-at",
        applies_to: "semantic model (noetaxis model)",
        what: "The oracle's buildSemanticModel stamps the model with generatedAt, the caller's clock in milliseconds; Rust prints no timestamp. The oracle's generatedAt is checked to be a number, then dropped.",
        why: "A timestamp differs on every run, so the Rust output leaves it out to stay byte-identical across runs (docs/decisions/0010-intelligence-engine-boundary.md).",
    },
    IntendedDifference {
        difference: Difference::ProfileTableExactness,
        id: "profile-table-exactness",
        applies_to: "table profiles (noetaxis profile)",
        what: "Rust prints rowCountExactness and sampleSize for each table; the oracle has neither. rowCountExactness is checked to be exact and sampleSize null, since every dataset here is under the default row budget, then both are dropped.",
        why: "Rust profiles a table over its row budget on a sample and marks how the row count was obtained; the oracle always reads the whole table (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
    },
    IntendedDifference {
        difference: Difference::ProfileColumnExactness,
        id: "profile-column-exactness",
        applies_to: "column profiles (noetaxis profile)",
        what: "Rust prints an exactness object for each column, one marker per statistic; the oracle has none. Every marker is checked to be exact, then the object is dropped.",
        why: "A column of a sampled table has sampled statistics, and the output says so per statistic; the oracle never samples (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
    },
    IntendedDifference {
        difference: Difference::ProfileObservations,
        id: "profile-observations",
        applies_to: "profile document (noetaxis profile)",
        what: "Rust prints a top-level observations list beside the tables; the oracle returns profiles only. The list is checked to be empty, then dropped.",
        why: "Rust reports a table or column it cannot read, such as one its role may not select, instead of failing the run; the oracle fails on any error, and no data file here has one (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
    },
    IntendedDifference {
        difference: Difference::RelationshipKind,
        id: "relationship-kind",
        applies_to: "relationships (noetaxis discover)",
        what: "Rust prints kind, declared or inferred, for each relationship; the oracle infers only and has no kind. kind is checked to be inferred, since data files declare no foreign key, then dropped.",
        why: "Rust reports the foreign keys a database declares apart from the inferred edges (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
    },
    IntendedDifference {
        difference: Difference::RelationshipProvenance,
        id: "relationship-provenance",
        applies_to: "relationships (noetaxis discover)",
        what: "Rust prints provenance, its source and constraint name, for each relationship; the oracle has none. It is checked to be source inference with constraint null, then dropped.",
        why: "Rust records where a relationship comes from: a constraint, inference or a verdicts override (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
    },
    IntendedDifference {
        difference: Difference::RelationshipObservedAt,
        id: "relationship-observed-at",
        applies_to: "relationships (noetaxis discover)",
        what: "Rust prints observedAt, the time of the run in Unix milliseconds, for each relationship; the oracle's relationships carry no time. It is checked to be one integer for every relationship of the run, then dropped.",
        why: "A relationship records when it was observed; a timestamp differs on every run, so it cannot be compared (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
    },
    IntendedDifference {
        difference: Difference::DiscoverObservations,
        id: "discover-observations",
        applies_to: "discover document (noetaxis discover)",
        what: "Rust prints a top-level observations list beside the relationships; the oracle returns relationships only. The list is checked to be empty, then dropped.",
        why: "Rust reports what profiling could not read and the declared keys it could not report instead of failing the run; no data file here has one (docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md).",
    },
];

/// The intended differences one comparison really hit.
#[derive(Default)]
struct Hits(BTreeSet<Difference>);

impl Hits {
    /// Records that `difference` really changed or dropped something.
    fn hit(&mut self, difference: Difference) {
        self.0.insert(difference);
    }
}

fn entry(difference: Difference) -> &'static IntendedDifference {
    INTENDED_DIFFERENCES
        .iter()
        .find(|entry| entry.difference == difference)
        .unwrap()
}

fn ids(differences: &BTreeSet<Difference>) -> Vec<&'static str> {
    differences
        .iter()
        .map(|difference| entry(*difference).id)
        .collect()
}

// ---- Comparisons ---------------------------------------------------------------

/// A dataset: its folder under the root and its folder in the capture.
#[derive(Clone, Copy, Debug)]
struct Dataset {
    folder: &'static str,
    captured: &'static str,
}

const DATA: Dataset = Dataset {
    folder: "fixtures/data",
    captured: "data",
};
const EVAL: Dataset = Dataset {
    folder: "evals/dataset",
    captured: "dataset",
};
const EVAL_HARD: Dataset = Dataset {
    folder: "evals/dataset-hard",
    captured: "dataset-hard",
};

/// One comparison, run by exactly one test.
#[derive(Clone, Copy, Debug)]
enum Comparison {
    Tables,
    Schema(&'static str),
    Query(&'static str),
    Profile(Dataset),
    Discover(Dataset),
    Model(Dataset),
}

const SCHEMA_HITS: &[Difference] = &[
    Difference::SchemaQualifier,
    Difference::SchemaIdentifierQuoting,
    Difference::SchemaColumnPosition,
    Difference::SchemaNullability,
];

const PROFILE_HITS: &[Difference] = &[
    Difference::ProfileGeneratedAt,
    Difference::ProfileTableExactness,
    Difference::ProfileColumnExactness,
    Difference::ProfileObservations,
];

const DISCOVER_HITS: &[Difference] = &[
    Difference::RelationshipOrder,
    Difference::RelationshipKind,
    Difference::RelationshipProvenance,
    Difference::RelationshipObservedAt,
    Difference::DiscoverObservations,
];

const MODEL_HITS: &[Difference] = &[
    Difference::ModelAssociationOrder,
    Difference::ModelGeneratedAt,
];

/// Exactly the intended differences `comparison` must hit.
fn expected_hits(comparison: Comparison) -> &'static [Difference] {
    match comparison {
        Comparison::Tables | Comparison::Schema(_) => SCHEMA_HITS,
        Comparison::Query(name) => match name {
            "payments-every-row" => &[Difference::QueryRealRendering],
            "users-unordered" => &[
                Difference::QueryTextQuoting,
                Difference::QueryUnorderedRowOrder,
            ],
            "total-per-user" => &[Difference::QueryTextQuoting, Difference::QueryRealRendering],
            _ => &[Difference::QueryTextQuoting],
        },
        Comparison::Profile(_) => PROFILE_HITS,
        Comparison::Discover(_) => DISCOVER_HITS,
        Comparison::Model(_) => MODEL_HITS,
    }
}

/// Runs `comparison` and checks that it hit exactly the intended differences
/// [`expected_hits`] declares for it.
fn check(comparison: Comparison) {
    let mut hits = Hits::default();
    match comparison {
        Comparison::Tables => compare_tables(&mut hits),
        Comparison::Schema(stem) => compare_schema(stem, &mut hits),
        Comparison::Query(name) => compare_query(name, &mut hits),
        Comparison::Profile(dataset) => compare_profiles(dataset, &mut hits),
        Comparison::Discover(dataset) => compare_relationships(dataset, &mut hits),
        Comparison::Model(dataset) => compare_model(dataset, &mut hits),
    }
    let expected: BTreeSet<Difference> = expected_hits(comparison).iter().copied().collect();
    assert!(
        hits.0 == expected,
        "{comparison:?} hit the intended differences {:?}, but declares {:?}: \
         an entry declared and not hit no longer applies here, and an entry hit \
         and not declared started to apply here",
        ids(&hits.0),
        ids(&expected),
    );
}

/// Defines one test per comparison, and [`COMPARISONS`], the list of every
/// comparison a test runs, so the two cannot drift apart.
macro_rules! comparisons {
    ($($name:ident => $comparison:expr,)*) => {
        const COMPARISONS: &[Comparison] = &[$($comparison,)*];
        $(
            #[test]
            fn $name() {
                check($comparison);
            }
        )*
    };
}

comparisons! {
    discovery_finds_the_same_tables_in_fixtures_data => Comparison::Tables,
    discovery_events_csv_has_the_same_columns_in_order_with_the_same_types => Comparison::Schema("events"),
    discovery_payments_csv_has_the_same_columns_in_order_with_the_same_types => Comparison::Schema("payments"),
    discovery_users_csv_has_the_same_columns_in_order_with_the_same_types => Comparison::Schema("users"),
    query_users_every_row => Comparison::Query("users-every-row"),
    query_payments_every_row => Comparison::Query("payments-every-row"),
    query_events_count_per_event_type => Comparison::Query("events-per-type"),
    query_users_without_order_by => Comparison::Query("users-unordered"),
    query_join_users_and_payments_total_per_user => Comparison::Query("total-per-user"),
    query_join_users_and_events_events_per_plan_and_type => Comparison::Query("events-per-plan-and-type"),
    profile_fixtures_data_has_the_same_row_counts_columns_and_statistics => Comparison::Profile(DATA),
    profile_evals_dataset_has_the_same_row_counts_columns_and_statistics => Comparison::Profile(EVAL),
    profile_evals_dataset_hard_has_the_same_row_counts_columns_and_statistics => Comparison::Profile(EVAL_HARD),
    discover_fixtures_data_yields_the_same_relationships_with_the_same_evidence => Comparison::Discover(DATA),
    discover_evals_dataset_yields_the_same_relationships_with_the_same_evidence => Comparison::Discover(EVAL),
    discover_evals_dataset_hard_yields_the_same_relationships_with_the_same_evidence => Comparison::Discover(EVAL_HARD),
    model_fixtures_data_yields_the_same_entities_dimensions_measures_and_associations => Comparison::Model(DATA),
    model_evals_dataset_yields_the_same_entities_dimensions_measures_and_associations => Comparison::Model(EVAL),
    model_evals_dataset_hard_yields_the_same_entities_dimensions_measures_and_associations => Comparison::Model(EVAL_HARD),
}

#[test]
fn every_intended_difference_is_expected_by_a_comparison() {
    println!(
        "Intended differences ({}), each with its reason:",
        INTENDED_DIFFERENCES.len()
    );
    for entry in &INTENDED_DIFFERENCES {
        println!("- {} [{}]: {}", entry.id, entry.applies_to, entry.what);
        println!("  why: {}", entry.why);
    }

    let registered: Vec<Difference> = INTENDED_DIFFERENCES
        .iter()
        .map(|entry| entry.difference)
        .collect();
    let unique: BTreeSet<Difference> = registered.iter().copied().collect();
    assert_eq!(
        unique.len(),
        registered.len(),
        "an entry is registered twice"
    );
    let unique_ids: BTreeSet<&str> = INTENDED_DIFFERENCES.iter().map(|entry| entry.id).collect();
    assert_eq!(
        unique_ids.len(),
        registered.len(),
        "an id is registered twice"
    );

    let expected: BTreeSet<Difference> = COMPARISONS
        .iter()
        .flat_map(|comparison| expected_hits(*comparison).iter().copied())
        .collect();
    let stale: BTreeSet<Difference> = unique.difference(&expected).copied().collect();
    assert!(
        stale.is_empty(),
        "intended differences that no comparison expects to hit: {:?}",
        ids(&stale)
    );
}

// ---- Processes and files ---------------------------------------------------------

/// The stdout of a `noetaxis` run from the root that must succeed without
/// writing to stderr.
fn noetaxis(args: &[String]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxis"))
        .current_dir(ROOT)
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    String::from_utf8(output.stdout).unwrap()
}

fn captured(file: &str) -> Value {
    let path = Path::new(CAPTURE).join(file);
    serde_json::from_str(&fs::read_to_string(&path).unwrap())
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The captured file `file` of `dataset`, after checking that its top-level
/// keys are exactly `generatedAt`, the oracle's clock when it wrote the
/// folder, and `field`, which is returned.
fn captured_field(dataset: Dataset, file: &str, field: &str) -> Value {
    let mut document = captured(&format!("{}/{file}", dataset.captured));
    assert_eq!(
        keys(&document, file),
        BTreeSet::from(["generatedAt", field]),
        "the keys of {file}"
    );
    document[field].take()
}

fn object<'a>(value: &'a Value, what: &str) -> &'a serde_json::Map<String, Value> {
    value
        .as_object()
        .unwrap_or_else(|| panic!("{what} is not an object: {value}"))
}

/// The keys of the object `value`.
fn keys<'a>(value: &'a Value, what: &str) -> BTreeSet<&'a str> {
    object(value, what).keys().map(String::as_str).collect()
}

fn list<'a>(value: &'a Value, what: &str) -> &'a Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{what} is not a list: {value}"))
}

fn string<'a>(value: &'a Value, what: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what} is not a string: {value}"))
}

/// The JSON document `noetaxis <command>` prints, which ends with one newline.
fn document(command: &str, files: &[String]) -> Value {
    let mut args = vec![command.to_owned()];
    args.extend_from_slice(files);
    let output = noetaxis(&args);
    assert!(output.ends_with("}\n"), "{command}: {output}");
    assert!(!output.ends_with("\n\n"), "{command}: {output}");
    serde_json::from_str(&output).unwrap()
}

/// `value` with every number as a double, as `JSON.parse` reads it.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Number(number) => Value::Number(Number::from_f64(number.as_f64().unwrap()).unwrap()),
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The path and both values of the first difference between `left` and
/// `right`, or `None` when they are equal.
fn first_difference(left: &Value, right: &Value, at: &str) -> Option<String> {
    match (left, right) {
        (Value::Array(left_items), Value::Array(right_items)) => {
            for (index, (left_item, right_item)) in left_items.iter().zip(right_items).enumerate() {
                if let Some(found) =
                    first_difference(left_item, right_item, &format!("{at}[{index}]"))
                {
                    return Some(found);
                }
            }
            (left_items.len() != right_items.len()).then(|| {
                format!(
                    "{at}: Rust has {} items, the oracle {}",
                    left_items.len(),
                    right_items.len()
                )
            })
        }
        (Value::Object(left_fields), Value::Object(right_fields)) => {
            let keys: BTreeSet<&String> = left_fields.keys().chain(right_fields.keys()).collect();
            keys.into_iter().find_map(|key| {
                let path = format!("{at}.{key}");
                match (left_fields.get(key), right_fields.get(key)) {
                    (Some(left_value), Some(right_value)) => {
                        first_difference(left_value, right_value, &path)
                    }
                    (Some(left_value), None) => {
                        Some(format!("{path}: only Rust has it: {left_value}"))
                    }
                    (None, Some(right_value)) => {
                        Some(format!("{path}: only the oracle has it: {right_value}"))
                    }
                    (None, None) => None,
                }
            })
        }
        _ => (left != right).then(|| format!("{at}: Rust {left}, the oracle {right}")),
    }
}

/// Asserts that the Rust value equals the captured oracle value, numbers
/// compared as doubles, naming the first difference and both documents.
fn assert_same(what: &str, rust: &Value, oracle: &Value) {
    let rust = canonical(rust);
    let oracle = canonical(oracle);
    if let Some(difference) = first_difference(&rust, &oracle, "$") {
        panic!(
            "{what}: Rust and the captured oracle differ at {difference}\n\
             --- Rust ---\n{}\n--- oracle ---\n{}",
            serde_json::to_string_pretty(&rust).unwrap(),
            serde_json::to_string_pretty(&oracle).unwrap(),
        );
    }
}

// ---- Discovery -------------------------------------------------------------------

/// A table and its columns' names and types.
#[derive(Debug, PartialEq)]
struct Table {
    name: String,
    columns: Vec<(String, String)>,
}

/// The double-quoted identifier at the start of `text`, unquoted, and the
/// text after it.
fn unquote_identifier<'a>(text: &'a str, hits: &mut Hits) -> (String, &'a str) {
    let inner = text
        .strip_prefix('"')
        .unwrap_or_else(|| panic!("not a quoted identifier: {text}"));
    let mut name = String::new();
    let mut chars = inner.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        if character != '"' {
            name.push(character);
        } else if chars.peek().map(|(_, next)| *next) == Some('"') {
            name.push('"');
            chars.next();
        } else {
            hits.hit(Difference::SchemaIdentifierQuoting);
            return (name, &inner[index + 1..]);
        }
    }
    panic!("unterminated quoted identifier: {text}")
}

/// Parses the one table block `noetaxis schema <file>` prints for a data file.
fn parse_rust_schema(output: &str, hits: &mut Hits) -> Table {
    let body = output
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("the schema output ends with a newline: {output}"));
    let mut lines = body.split('\n');
    let header = lines.next().unwrap();
    let qualified = header
        .strip_prefix("table ")
        .unwrap_or_else(|| panic!("unexpected first schema line: {header}"));
    let (schema, rest) = unquote_identifier(qualified, hits);
    let rest = rest
        .strip_prefix('.')
        .unwrap_or_else(|| panic!("unexpected first schema line: {header}"));
    let (mut name, rest) = unquote_identifier(rest, hits);
    assert!(rest.is_empty(), "unexpected first schema line: {header}");
    if schema == "main" {
        hits.hit(Difference::SchemaQualifier);
    } else {
        name = format!("{schema}.{name}");
    }
    let columns = lines
        .enumerate()
        .map(|(index, line)| {
            let numbered = line
                .strip_prefix("  ")
                .unwrap_or_else(|| panic!("unexpected schema line: {line}"));
            let (position, rest) = numbered
                .split_once(' ')
                .unwrap_or_else(|| panic!("unexpected schema line: {line}"));
            assert_eq!(
                position.parse::<usize>().ok(),
                Some(index + 1),
                "position of column line: {line}"
            );
            hits.hit(Difference::SchemaColumnPosition);
            let (column, rest) = unquote_identifier(rest, hits);
            let rest = rest
                .strip_prefix(' ')
                .unwrap_or_else(|| panic!("unexpected schema line: {line}"));
            let column_type = rest
                .strip_suffix(" NOT NULL")
                .or_else(|| rest.strip_suffix(" NULL"))
                .unwrap_or_else(|| panic!("unexpected schema line: {line}"));
            assert!(!column_type.is_empty(), "unexpected schema line: {line}");
            hits.hit(Difference::SchemaNullability);
            (column, column_type.to_owned())
        })
        .collect();
    Table { name, columns }
}

fn fixture(stem: &str) -> String {
    format!("{FIXTURES}/{stem}.csv")
}

fn rust_table(stem: &str, hits: &mut Hits) -> Table {
    parse_rust_schema(&noetaxis(&["schema".to_owned(), fixture(stem)]), hits)
}

/// The tables the oracle's `loadFolder` loaded from `fixtures/data`.
fn oracle_tables() -> Vec<Table> {
    let document = captured("data-queries.json");
    list(&document["tables"], "data-queries.json tables")
        .iter()
        .map(|table| Table {
            name: string(&table["name"], "table name").to_owned(),
            columns: list(&table["columns"], "table columns")
                .iter()
                .map(|column| {
                    (
                        string(&column["name"], "column name").to_owned(),
                        string(&column["type"], "column type").to_owned(),
                    )
                })
                .collect(),
        })
        .collect()
}

const STEMS: [&str; 3] = ["events", "payments", "users"];

fn compare_tables(hits: &mut Hits) {
    let mut rust: Vec<String> = STEMS
        .iter()
        .map(|stem| rust_table(stem, hits).name)
        .collect();
    let mut oracle: Vec<String> = oracle_tables()
        .into_iter()
        .map(|table| table.name)
        .collect();
    rust.sort();
    oracle.sort();
    assert_eq!(rust, oracle, "the tables of fixtures/data");
}

fn compare_schema(stem: &str, hits: &mut Hits) {
    let rust = rust_table(stem, hits);
    let oracle = oracle_tables()
        .into_iter()
        .find(|table| table.name == stem)
        .unwrap_or_else(|| panic!("the oracle loaded no table {stem}"));
    assert_eq!(rust, oracle, "the columns of {stem}.csv");
}

// ---- Queries ---------------------------------------------------------------------

/// A typed value of a result cell.
#[derive(Clone, Debug, PartialEq)]
enum Cell {
    Null,
    Bool(bool),
    Int(i128),
    Real(f64),
    Text(String),
}

#[derive(Debug, PartialEq)]
struct QueryResult {
    columns: Vec<String>,
    rows: Vec<Vec<Cell>>,
}

/// A query of `rust-parity.test.ts`, with the name of its captured result.
struct QueryCase {
    name: &'static str,
    stems: &'static [&'static str],
    sql: &'static str,
    /// False for a query without ORDER BY, compared as a sorted multiset.
    ordered: bool,
}

const QUERIES: [QueryCase; 6] = [
    QueryCase {
        name: "users-every-row",
        stems: &["users"],
        sql: "SELECT id, name, plan FROM users ORDER BY id",
        ordered: true,
    },
    QueryCase {
        name: "payments-every-row",
        stems: &["payments"],
        sql: "SELECT id, user_id, amount FROM payments ORDER BY id",
        ordered: true,
    },
    QueryCase {
        name: "events-per-type",
        stems: &["events"],
        sql: "SELECT event_type, count(*) AS n FROM events GROUP BY event_type ORDER BY event_type",
        ordered: true,
    },
    QueryCase {
        name: "users-unordered",
        stems: &["users"],
        sql: "SELECT plan, name FROM users",
        ordered: false,
    },
    QueryCase {
        name: "total-per-user",
        stems: &["users", "payments"],
        sql: "SELECT u.name, count(*) AS payments, sum(p.amount) AS total, max(p.amount) AS largest \
              FROM users u JOIN payments p ON p.user_id = u.id GROUP BY u.name ORDER BY u.name",
        ordered: true,
    },
    QueryCase {
        name: "events-per-plan-and-type",
        stems: &["events", "users"],
        sql: "SELECT u.plan, e.event_type, count(*) AS n FROM events e JOIN users u ON u.id = e.user_id \
              GROUP BY u.plan, e.event_type ORDER BY u.plan, e.event_type",
        ordered: true,
    },
];

fn is_integer(field: &str) -> bool {
    let digits = field.strip_prefix('-').unwrap_or(field);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `field` is a decimal number, with an optional fraction and
/// exponent, as the oracle check's `/^-?\d+(\.\d+)?(e[+-]?\d+)?$/i` reads it.
fn is_real(field: &str) -> bool {
    let (mantissa, exponent) = match field.find(['e', 'E']) {
        Some(index) => (&field[..index], Some(&field[index + 1..])),
        None => (field, None),
    };
    let mantissa_ok = match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            is_integer(whole)
                && !fraction.is_empty()
                && fraction.bytes().all(|b| b.is_ascii_digit())
        }
        None => is_integer(mantissa),
    };
    let exponent_ok = exponent.is_none_or(|exponent| {
        let digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    });
    mantissa_ok && exponent_ok
}

/// Parses one field of the `noetaxis query` output into a typed value.
fn parse_rust_field(field: &str, hits: &mut Hits) -> Cell {
    if field == "NULL" {
        return Cell::Null;
    }
    if field == "true" || field == "false" {
        return Cell::Bool(field == "true");
    }
    if let Some(inner) = field
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .filter(|inner| inner.replace("''", "").find('\'').is_none())
    {
        hits.hit(Difference::QueryTextQuoting);
        return Cell::Text(inner.replace("''", "'"));
    }
    if is_integer(field) {
        return Cell::Int(field.parse().unwrap());
    }
    if is_real(field) {
        let value: f64 = field.parse().unwrap();
        // The shortest decimal form of the double, the form of a JS number.
        if format!("{value}") != field {
            hits.hit(Difference::QueryRealRendering);
        }
        return Cell::Real(value);
    }
    panic!("unparsed field of the Rust query output: {field}")
}

fn parse_rust_query(output: &str, hits: &mut Hits) -> QueryResult {
    let body = output
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("the query output ends with a newline: {output}"));
    let mut lines = body.split('\n');
    let columns: Vec<String> = lines
        .next()
        .unwrap()
        .split('\t')
        .map(str::to_owned)
        .collect();
    let rows = lines
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), columns.len(), "field count of row: {line}");
            fields
                .into_iter()
                .map(|field| parse_rust_field(field, hits))
                .collect()
        })
        .collect();
    QueryResult { columns, rows }
}

/// A captured value: `null`, a string for text, `{"int": "<decimal>"}` for an
/// integer and `{"real": <number>}` for a double.
fn oracle_cell(value: &Value) -> Cell {
    match value {
        Value::Null => Cell::Null,
        Value::String(text) => Cell::Text(text.clone()),
        Value::Object(fields) if fields.len() == 1 => match fields.iter().next().unwrap() {
            (kind, Value::String(decimal)) if kind == "int" => Cell::Int(decimal.parse().unwrap()),
            (kind, Value::Number(number)) if kind == "real" => Cell::Real(number.as_f64().unwrap()),
            _ => panic!("unsupported captured value: {value}"),
        },
        _ => panic!("unsupported captured value: {value}"),
    }
}

/// The captured result of the query `name`, after checking that it was
/// captured for the same SQL and ordering as `case`.
fn oracle_query(case: &QueryCase) -> QueryResult {
    let document = captured("data-queries.json");
    let query = list(&document["queries"], "data-queries.json queries")
        .iter()
        .find(|query| query["name"] == case.name)
        .unwrap_or_else(|| panic!("data-queries.json holds no query {}", case.name));
    assert_eq!(query["sql"], case.sql, "the captured SQL of {}", case.name);
    assert_eq!(query["ordered"], case.ordered, "ordered of {}", case.name);
    QueryResult {
        columns: list(&query["columns"], "columns")
            .iter()
            .map(|column| string(column, "column").to_owned())
            .collect(),
        rows: list(&query["rows"], "rows")
            .iter()
            .map(|row| list(row, "row").iter().map(oracle_cell).collect())
            .collect(),
    }
}

/// Sorts the rows as a multiset; records a hit when their order changed.
fn sort_rows(result: QueryResult, hits: &mut Hits) -> QueryResult {
    let key = |row: &Vec<Cell>| format!("{row:?}");
    let mut rows = result.rows.clone();
    rows.sort_by_key(key);
    if rows != result.rows {
        hits.hit(Difference::QueryUnorderedRowOrder);
    }
    QueryResult {
        columns: result.columns,
        rows,
    }
}

fn compare_query(name: &str, hits: &mut Hits) {
    let case = QUERIES
        .iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("no query case {name}"));
    let mut args = vec!["query".to_owned()];
    args.extend(case.stems.iter().map(|stem| fixture(stem)));
    args.push(case.sql.to_owned());
    let rust = parse_rust_query(&noetaxis(&args), hits);
    let oracle = oracle_query(case);
    if case.ordered {
        assert_eq!(rust, oracle, "the rows of {name}");
    } else {
        assert_eq!(
            sort_rows(rust, hits),
            sort_rows(oracle, hits),
            "the rows of {name} as a multiset"
        );
    }
}

// ---- Profiles and relationships ---------------------------------------------------

/// The repository-relative path of each data file of `dataset`, in the order
/// of the oracle's tables: the one file of the folder whose name without its
/// extension is the table name.
fn dataset_files(dataset: Dataset) -> Vec<String> {
    let names: Vec<String> = fs::read_dir(Path::new(ROOT).join(dataset.folder))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    list(
        &captured_field(dataset, "schema.json", "tables"),
        "schema.json tables",
    )
    .iter()
    .map(|table| {
        let table = string(&table["tableName"], "tableName");
        let matches: Vec<&String> = names
            .iter()
            .filter(|name| {
                Path::new(name).file_stem().and_then(|stem| stem.to_str()) == Some(table)
            })
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "files of {} named after table {table}: {matches:?}",
            dataset.folder
        );
        format!("{}/{}", dataset.folder, matches[0])
    })
    .collect()
}

/// The `field` list of a Rust document, after checking that its top-level
/// observations list is empty and dropping it.
fn without_observations(
    mut document: Value,
    field: &str,
    difference: Difference,
    hits: &mut Hits,
) -> Vec<Value> {
    let fields = document.as_object_mut().unwrap();
    if let Some(observations) = fields.remove("observations") {
        assert_eq!(
            observations,
            Value::Array(Vec::new()),
            "observations of the {field} document"
        );
        hits.hit(difference);
    }
    let keys: BTreeSet<&str> = fields.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([field]),
        "the keys of the {field} document"
    );
    match fields.remove(field) {
        Some(Value::Array(items)) => items,
        other => panic!("{field} is not a list: {other:?}"),
    }
}

/// Every statistic of a column read whole, as Rust marks it.
fn all_exact() -> Value {
    serde_json::json!({
        "nullCount": "exact",
        "distinctCount": "exact",
        "min": "exact",
        "max": "exact",
        "avg": "exact",
        "topValues": "exact",
    })
}

/// The Rust table profiles of `dataset` in the oracle's shape: the exactness
/// markers and sample size are checked to say the table was read whole, and
/// the observations to be empty, then dropped.
fn rust_profiles(dataset: Dataset, hits: &mut Hits) -> Value {
    let document = document("profile", &dataset_files(dataset));
    let tables = without_observations(document, "tables", Difference::ProfileObservations, hits);
    Value::Array(
        tables
            .into_iter()
            .map(|mut table| {
                let name = table["tableName"].to_string();
                let fields = table.as_object_mut().unwrap();
                let exactness = fields.remove("rowCountExactness");
                let sample = fields.remove("sampleSize");
                if exactness.is_some() || sample.is_some() {
                    assert_eq!(
                        exactness,
                        Some(Value::from("exact")),
                        "rowCountExactness of {name}"
                    );
                    assert_eq!(sample, Some(Value::Null), "sampleSize of {name}");
                    hits.hit(Difference::ProfileTableExactness);
                }
                let Some(Value::Array(columns)) = fields.get_mut("columns") else {
                    panic!("the columns of {name} are not a list");
                };
                for column in columns {
                    let column_name = column["name"].to_string();
                    let column = column.as_object_mut().unwrap();
                    if let Some(exactness) = column.remove("exactness") {
                        assert_eq!(exactness, all_exact(), "exactness of {name}.{column_name}");
                        hits.hit(Difference::ProfileColumnExactness);
                    }
                }
                table
            })
            .collect(),
    )
}

/// The oracle's table profiles of `dataset` without their timestamp, which
/// the Rust side does not print.
fn oracle_profiles(dataset: Dataset, hits: &mut Hits) -> Value {
    let tables = captured_field(dataset, "schema.json", "tables");
    Value::Array(
        list(&tables, "schema.json tables")
            .iter()
            .map(|table| {
                let mut table = table.clone();
                let name = table["tableName"].to_string();
                let generated_at = table.as_object_mut().unwrap().remove("generatedAt");
                assert!(
                    generated_at.as_ref().is_some_and(Value::is_number),
                    "generatedAt of {name}: {generated_at:?}"
                );
                hits.hit(Difference::ProfileGeneratedAt);
                table
            })
            .collect(),
    )
}

fn compare_profiles(dataset: Dataset, hits: &mut Hits) {
    let rust = rust_profiles(dataset, hits);
    let oracle = oracle_profiles(dataset, hits);
    assert_same(&format!("profile of {}", dataset.folder), &rust, &oracle);
}

/// The oracle's `relationshipKey` of a relationship.
fn relationship_key(relationship: &Value) -> String {
    let part = |end: &str| {
        format!(
            "{}.{}",
            string(&relationship[end]["table"], "table"),
            string(&relationship[end]["column"], "column")
        )
    };
    format!("{}->{}", part("from"), part("to"))
}

/// The Rust relationships of `dataset` in the oracle's shape: kind,
/// provenance and observedAt are checked to be those of an inferred
/// relationship of this run, and the observations to be empty, then dropped.
fn rust_relationships(dataset: Dataset, hits: &mut Hits) -> Value {
    let document = document("discover", &dataset_files(dataset));
    let relationships = without_observations(
        document,
        "relationships",
        Difference::DiscoverObservations,
        hits,
    );
    let mut stamps = BTreeSet::new();
    let compared = relationships
        .into_iter()
        .map(|mut relationship| {
            let key = relationship["key"].to_string();
            let fields = relationship.as_object_mut().unwrap();
            if let Some(kind) = fields.remove("kind") {
                assert_eq!(kind, "inferred", "kind of {key}");
                hits.hit(Difference::RelationshipKind);
            }
            if let Some(provenance) = fields.remove("provenance") {
                assert_eq!(
                    provenance,
                    serde_json::json!({"source": "inference", "constraint": null}),
                    "provenance of {key}"
                );
                hits.hit(Difference::RelationshipProvenance);
            }
            if let Some(observed_at) = fields.remove("observedAt") {
                let stamp = observed_at.as_u64().unwrap_or_else(|| {
                    panic!("observedAt of {key} is not an integer: {observed_at}")
                });
                stamps.insert(stamp);
                hits.hit(Difference::RelationshipObservedAt);
            }
            relationship
        })
        .collect();
    assert!(
        stamps.len() <= 1,
        "one observedAt for every relationship of {}: {stamps:?}",
        dataset.folder
    );
    Value::Array(compared)
}

/// The oracle's relationships of `dataset` in its own order, each with its
/// key, in the shape `noetaxis discover` prints.
fn oracle_relationships(dataset: Dataset) -> Vec<Value> {
    let relationships = captured_field(dataset, "relationships.json", "relationships");
    list(&relationships, "relationships.json relationships")
        .iter()
        .map(|relationship| {
            assert_eq!(
                keys(relationship, "relationship"),
                BTreeSet::from(["cardinality", "confidence", "from", "signals", "to"]),
                "the keys of a relationship of relationships.json"
            );
            let mut keyed = relationship.clone();
            keyed.as_object_mut().unwrap().insert(
                "key".to_owned(),
                Value::from(relationship_key(relationship)),
            );
            keyed
        })
        .collect()
}

/// `relationships` in the documented Rust order, confidence descending and
/// then key ascending.
fn rust_order(relationships: &[Value]) -> Vec<Value> {
    let mut sorted = relationships.to_vec();
    sorted.sort_by(|left, right| {
        let confidence = |relationship: &Value| relationship["confidence"].as_f64().unwrap();
        confidence(right)
            .total_cmp(&confidence(left))
            .then_with(|| string(&left["key"], "key").cmp(string(&right["key"], "key")))
    });
    sorted
}

fn compare_relationships(dataset: Dataset, hits: &mut Hits) {
    let rust = rust_relationships(dataset, hits);
    let oracle = oracle_relationships(dataset);
    let ordered = rust_order(&oracle);
    if ordered != oracle {
        hits.hit(Difference::RelationshipOrder);
    }
    assert_same(
        &format!("discover of {}", dataset.folder),
        &rust,
        &Value::Array(ordered),
    );
}

// ---- Semantic model ----------------------------------------------------------------
//
// Both sides go through the same shape check.
// An optional key (grain, values, column) stays absent when absent, so a key
// present on one side only is a difference the comparison reports.
// A key outside the compared shape fails the check instead of being dropped.

/// Asserts that `value` is an object whose keys are all among `known` and
/// that holds every key of `required`.
fn check_keys(value: &Value, known: &[&str], required: &[&str], what: &str) {
    let fields = object(value, what);
    let unknown: Vec<&String> = fields
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .collect();
    assert!(
        unknown.is_empty(),
        "keys of {what} outside the compared shape: {unknown:?}"
    );
    for key in required {
        assert!(fields.contains_key(*key), "{what} has no {key}");
    }
}

fn check_strings(value: &Value, what: &str) {
    for item in list(value, what) {
        string(item, what);
    }
}

/// Checks the shape of the entities of one side's model and returns them.
fn compared_entities(entities: &Value, side: &str) -> Vec<Value> {
    list(entities, &format!("the {side} entities"))
        .iter()
        .enumerate()
        .map(|(index, entity)| {
            let what = format!("{side} entity {index}");
            let lists = ["synonyms", "belongsTo", "hasMany", "hasOne"];
            let known = [
                "name",
                "table",
                "synonyms",
                "dimensions",
                "measures",
                "belongsTo",
                "hasMany",
                "hasOne",
            ];
            check_keys(entity, &known, &known, &what);
            string(&entity["name"], &format!("{what}.name"));
            string(&entity["table"], &format!("{what}.table"));
            for key in lists {
                check_strings(&entity[key], &format!("{what}.{key}"));
            }
            for (position, dimension) in
                list(&entity["dimensions"], "dimensions").iter().enumerate()
            {
                let what = format!("{what} dimension {position}");
                check_keys(
                    dimension,
                    &["name", "column", "kind", "grain", "values"],
                    &["name", "column", "kind"],
                    &what,
                );
                for key in ["name", "column", "kind", "grain"] {
                    if let Some(value) = dimension.get(key) {
                        string(value, &format!("{what}.{key}"));
                    }
                }
                if let Some(values) = dimension.get("values") {
                    check_strings(values, &format!("{what}.values"));
                }
            }
            for (position, measure) in list(&entity["measures"], "measures").iter().enumerate() {
                let what = format!("{what} measure {position}");
                check_keys(
                    measure,
                    &["name", "agg", "column", "grain"],
                    &["name", "agg"],
                    &what,
                );
                for key in ["name", "agg", "column", "grain"] {
                    if let Some(value) = measure.get(key) {
                        string(value, &format!("{what}.{key}"));
                    }
                }
            }
            entity.clone()
        })
        .collect()
}

/// The association lists of `buildSemanticModel` for the entity of `table`,
/// as it builds them from `relationships` in their order: the entity names of
/// the other end, each once, in the order of the first relationship that
/// gives it.
fn associations(
    table: &str,
    relationships: &[Value],
    entity_names: &BTreeMap<String, String>,
) -> BTreeMap<&'static str, Vec<String>> {
    let mut lists: BTreeMap<&'static str, Vec<String>> = ["belongsTo", "hasMany", "hasOne"]
        .into_iter()
        .map(|key| (key, Vec::new()))
        .collect();
    let mut push = |key: &'static str, name: &String| {
        let names = lists.get_mut(key).unwrap();
        if !names.contains(name) {
            names.push(name.clone());
        }
    };
    for relationship in relationships {
        let from = string(&relationship["from"]["table"], "from.table");
        let to = string(&relationship["to"]["table"], "to.table");
        let (Some(from_name), Some(to_name)) = (entity_names.get(from), entity_names.get(to))
        else {
            continue;
        };
        if from == table {
            push("belongsTo", to_name);
        }
        if to == table {
            if relationship["cardinality"] == "one-to-one" {
                push("hasOne", from_name);
            } else {
                push("hasMany", from_name);
            }
        }
    }
    lists
}

/// The oracle's entities of `dataset` without the model's timestamp, each
/// association list put in the order the Rust relationship order gives.
fn oracle_entities(dataset: Dataset, hits: &mut Hits) -> Vec<Value> {
    let model = captured(&format!("{}/semantic-model.json", dataset.captured));
    assert_eq!(
        keys(&model, "semantic-model.json"),
        BTreeSet::from(["entities", "generatedAt"]),
        "the keys of semantic-model.json"
    );
    assert!(
        model["generatedAt"].is_number(),
        "generatedAt of the model of {}",
        dataset.folder
    );
    hits.hit(Difference::ModelGeneratedAt);

    let mut entities = compared_entities(&model["entities"], "oracle");
    let entity_names: BTreeMap<String, String> = entities
        .iter()
        .map(|entity| {
            (
                string(&entity["table"], "table").to_owned(),
                string(&entity["name"], "name").to_owned(),
            )
        })
        .collect();
    let oracle_order = oracle_relationships(dataset);
    let ordered = rust_order(&oracle_order);
    for entity in &mut entities {
        let table = string(&entity["table"], "table").to_owned();
        let as_captured = associations(&table, &oracle_order, &entity_names);
        let in_rust_order = associations(&table, &ordered, &entity_names);
        for (key, names) in in_rust_order {
            assert_eq!(
                entity[key],
                Value::from(as_captured[key].clone()),
                "{key} of {table} as the oracle's relationship order gives it, in {}",
                dataset.folder
            );
            let reordered = Value::from(names);
            if entity[key] != reordered {
                hits.hit(Difference::ModelAssociationOrder);
                entity[key] = reordered;
            }
        }
    }
    entities
}

fn compare_model(dataset: Dataset, hits: &mut Hits) {
    let rust_document = document("model", &dataset_files(dataset));
    let rust = compared_entities(&rust_document["entities"], "Rust");
    let oracle = oracle_entities(dataset, hits);
    assert_same(
        &format!("model of {}", dataset.folder),
        &Value::Array(rust),
        &Value::Array(oracle),
    );
}
