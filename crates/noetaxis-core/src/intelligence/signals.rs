//! The pure scoring functions of relationship discovery.
//!
//! Nothing here touches a connection: every function is deterministic over its
//! inputs, ported from the TypeScript implementation's `src/core/discovery/signals.ts`
//! with the same rules, weights and floors.

use std::collections::HashSet;

use super::kind::ColumnKind;

/// The minimum name similarity for a column pair to be worth a value-overlap
/// statement.
pub const NAME_SIMILARITY_FLOOR: f64 = 0.15;

/// The name similarity at or above which a name is an explicit reference to the
/// target.
pub const STRONG_NAME_SIMILARITY: f64 = 0.9;

/// The minimum value overlap for an edge to be reported at all.
pub const OVERLAP_FLOOR: f64 = 0.5;

/// The weight of the value overlap in the confidence.
const VALUE_OVERLAP_WEIGHT: f64 = 0.55;
/// The weight of the name similarity in the confidence.
const NAME_SIMILARITY_WEIGHT: f64 = 0.25;
/// The weight of the type match in the confidence.
const TYPE_MATCH_WEIGHT: f64 = 0.1;
/// The weight of the cardinality shape in the confidence.
const CARDINALITY_SHAPE_WEIGHT: f64 = 0.1;

/// The four signals of an inferred relationship, each from 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Signals {
    /// The share of the foreign column's distinct values found in the key column.
    pub value_overlap: f64,
    /// How explicitly the foreign column's name refers to the key; see
    /// [`name_similarity`].
    pub name_similarity: f64,
    /// How well the two columns' types agree; see [`type_match_score`].
    pub type_match: f64,
    /// Whether the pair has the shape of a many-to-one reference; see
    /// [`cardinality_shape_score`].
    pub cardinality_shape: f64,
}

/// Splits an identifier into lowercase tokens across snake_case and camelCase
/// boundaries.
///
/// A boundary is inserted between a lowercase ASCII letter or digit and the
/// uppercase ASCII letter after it, every run of characters that are not ASCII
/// letters or digits separates tokens, and empty tokens are dropped.
pub fn split_tokens(name: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            let boundary = character.is_ascii_uppercase()
                && previous
                    .is_some_and(|before| before.is_ascii_lowercase() || before.is_ascii_digit());
            if boundary && !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            current.push(character.to_ascii_lowercase());
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        previous = Some(character);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// A small singularizer, good enough for table-name heuristics: `ies` becomes
/// `y`, `ses` becomes `s`, and a final `s` not preceded by another `s` is dropped.
///
/// The result is lowercase.
pub fn singularize(word: &str) -> String {
    let lower = word.to_lowercase();
    if lower.len() > 3
        && let Some(stem) = lower.strip_suffix("ies")
    {
        return format!("{stem}y");
    }
    if lower.len() > 3
        && let Some(stem) = lower.strip_suffix("es")
        && stem.ends_with('s')
    {
        return stem.to_string();
    }
    if lower.len() > 1
        && !lower.ends_with("ss")
        && let Some(stem) = lower.strip_suffix('s')
    {
        return stem.to_string();
    }
    lower
}

/// The Jaccard index of two token lists taken as sets, 0 when either is empty.
fn jaccard(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let set_a: HashSet<&str> = a.iter().map(String::as_str).collect();
    let set_b: HashSet<&str> = b.iter().map(String::as_str).collect();
    let intersection = set_a.iter().filter(|token| set_b.contains(*token)).count();
    let union = set_a.union(&set_b).count();
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
    }
}

/// The name similarity between a foreign column and the key column of
/// `key_table` it might reference.
///
/// - 1 when the foreign column is `<singular key table>_<key column>`, such as
///   `user_id` for `users.id`;
/// - 1 when both columns have the same name and that name is not `id`;
/// - 0.9 when the foreign column is the singular key table, such as `user` for
///   `users.id`;
/// - otherwise the Jaccard index of the foreign column's tokens and the tokens of
///   `<key table> <key column>`, raised to 0.7 when the foreign tokens include the
///   singular key table.
///
/// Names are compared without regard to case.
pub fn name_similarity(foreign_column: &str, key_column: &str, key_table: &str) -> f64 {
    let foreign = foreign_column.to_lowercase();
    let key = key_column.to_lowercase();
    let table = singularize(key_table);

    if foreign == format!("{table}_{key}") {
        return 1.0;
    }
    if foreign == key && key != "id" {
        return 1.0;
    }
    if foreign == table {
        return 0.9;
    }

    let foreign_tokens = split_tokens(foreign_column);
    let key_tokens = split_tokens(&format!("{key_table} {key_column}"));
    let overlap = jaccard(&foreign_tokens, &key_tokens);

    if foreign_tokens.contains(&table) {
        return overlap.max(0.7);
    }
    overlap
}

/// Whether the column `name` of `table` is named like a surrogate key: `id`, a
/// name ending in `_id`, or `<singular table>_id`.
pub fn is_id_like(name: &str, table: &str) -> bool {
    let lower = name.to_lowercase();
    lower == "id" || lower.ends_with("_id") || lower == format!("{}_id", singularize(table))
}

/// Whether columns of kinds `a` and `b` can be joined at all: the same kind, or
/// numeric against text, since numbers stored as text still join after a cast.
pub fn is_type_compatible(a: ColumnKind, b: ColumnKind) -> bool {
    a == b
        || matches!(
            (a, b),
            (ColumnKind::Numeric, ColumnKind::Text) | (ColumnKind::Text, ColumnKind::Numeric)
        )
}

/// The type match of two columns judged by kind alone: 0.85 for the same kind,
/// 0.4 for compatible kinds and 0 otherwise.
///
/// [`type_match_score`] uses it when the declared types differ; discovery uses
/// it directly when a column has no declared type.
pub fn kind_match_score(foreign_kind: ColumnKind, key_kind: ColumnKind) -> f64 {
    if foreign_kind == key_kind {
        0.85
    } else if is_type_compatible(foreign_kind, key_kind) {
        0.4
    } else {
        0.0
    }
}

/// The type match of two columns: 1 when the declared type texts are equal
/// without regard to case, else [`kind_match_score`] of their kinds.
pub fn type_match_score(
    foreign_type: &str,
    key_type: &str,
    foreign_kind: ColumnKind,
    key_kind: ColumnKind,
) -> f64 {
    if foreign_type.to_uppercase() == key_type.to_uppercase() {
        return 1.0;
    }
    kind_match_score(foreign_kind, key_kind)
}

/// The cardinality shape of a pair: 1 for a clean many-to-one, 0.8 when both
/// sides are unique (one-to-one), and 0 when the key side is not unique.
pub fn cardinality_shape_score(key_unique: bool, foreign_unique: bool) -> f64 {
    match (key_unique, foreign_unique) {
        (false, _) => 0.0,
        (true, true) => 0.8,
        (true, false) => 1.0,
    }
}

/// The confidence of a relationship from 0 to 100: the weighted sum
/// `0.55 * value_overlap + 0.25 * name_similarity + 0.1 * type_match +
/// 0.1 * cardinality_shape`, added left to right, times 100, rounded half away
/// from zero.
pub fn confidence(signals: &Signals) -> u32 {
    let weighted = VALUE_OVERLAP_WEIGHT * signals.value_overlap
        + NAME_SIMILARITY_WEIGHT * signals.name_similarity
        + TYPE_MATCH_WEIGHT * signals.type_match
        + CARDINALITY_SHAPE_WEIGHT * signals.cardinality_shape;
    // Every signal is from 0 to 1, so the rounded value is from 0 to 100 and the
    // conversion is exact.
    (weighted * 100.0).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(name: &str) -> Vec<String> {
        split_tokens(name)
    }

    #[test]
    fn split_tokens_handles_snake_case_and_camel_case() {
        assert_eq!(tokens("user_id"), ["user", "id"]);
        assert_eq!(tokens("customerId"), ["customer", "id"]);
        assert_eq!(tokens("HTTPServer2Go"), ["httpserver2", "go"]);
        assert_eq!(tokens("__a--b  "), ["a", "b"]);
        assert_eq!(tokens("café_id"), ["caf", "id"]);
        assert!(tokens("_").is_empty());
    }

    #[test]
    fn singularize_covers_common_plural_forms() {
        assert_eq!(singularize("users"), "user");
        assert_eq!(singularize("companies"), "company");
        assert_eq!(singularize("addresses"), "address");
        assert_eq!(singularize("class"), "class");
        assert_eq!(singularize("Ies"), "ie");
        assert_eq!(singularize("s"), "s");
        assert_eq!(singularize("prod"), "prod");
    }

    #[test]
    fn name_similarity_rewards_canonical_foreign_key_conventions() {
        assert_eq!(name_similarity("user_id", "id", "users"), 1.0);
        assert_eq!(
            name_similarity("customer_id", "customer_id", "subscriptions"),
            1.0
        );
        assert_eq!(name_similarity("user", "id", "users"), 0.9);
    }

    #[test]
    fn name_similarity_stays_weak_for_bare_surrogate_ids() {
        assert!(name_similarity("id", "id", "payments") < 0.6);
        assert!(name_similarity("user_id", "id", "events") < 0.6);
    }

    #[test]
    fn name_similarity_falls_back_to_token_overlap() {
        // {region, code} against {region, cd}: one shared token of three, raised
        // to 0.7 because the foreign tokens name the singular table.
        assert_eq!(name_similarity("region_code", "region_cd", "region"), 0.7);
        // {user, id} against {accounts, id}: one shared token of three.
        assert_eq!(name_similarity("user_id", "id", "accounts"), 1.0 / 3.0);
        assert_eq!(name_similarity("amount", "price", "prices"), 0.0);
    }

    #[test]
    fn id_like_names_are_surrogate_keys() {
        assert!(is_id_like("id", "users"));
        assert!(is_id_like("ID", "users"));
        assert!(is_id_like("account_id", "users"));
        assert!(!is_id_like("region_cd", "region"));
        assert!(!is_id_like("sku", "prod"));
    }

    #[test]
    fn type_compatibility_and_match_scoring() {
        assert!(is_type_compatible(ColumnKind::Numeric, ColumnKind::Numeric));
        assert!(is_type_compatible(ColumnKind::Numeric, ColumnKind::Text));
        assert!(is_type_compatible(ColumnKind::Text, ColumnKind::Numeric));
        assert!(!is_type_compatible(ColumnKind::Numeric, ColumnKind::Date));
        assert_eq!(
            type_match_score("BIGINT", "BIGINT", ColumnKind::Numeric, ColumnKind::Numeric),
            1.0
        );
        assert_eq!(
            type_match_score("bigint", "BIGINT", ColumnKind::Numeric, ColumnKind::Numeric),
            1.0
        );
        assert_eq!(
            type_match_score(
                "INTEGER",
                "BIGINT",
                ColumnKind::Numeric,
                ColumnKind::Numeric
            ),
            0.85
        );
        assert_eq!(
            type_match_score("VARCHAR", "BIGINT", ColumnKind::Text, ColumnKind::Numeric),
            0.4
        );
        assert_eq!(
            type_match_score("DATE", "BIGINT", ColumnKind::Date, ColumnKind::Numeric),
            0.0
        );
    }

    #[test]
    fn cardinality_shape_distinguishes_many_to_one_from_one_to_one() {
        assert_eq!(cardinality_shape_score(true, false), 1.0);
        assert_eq!(cardinality_shape_score(true, true), 0.8);
        assert_eq!(cardinality_shape_score(false, false), 0.0);
        assert_eq!(cardinality_shape_score(false, true), 0.0);
    }

    #[test]
    fn confidence_is_100_for_a_perfect_foreign_key_and_lower_for_a_weak_name() {
        let perfect = Signals {
            value_overlap: 1.0,
            name_similarity: 1.0,
            type_match: 1.0,
            cardinality_shape: 1.0,
        };
        assert_eq!(confidence(&perfect), 100);

        let weak_name = confidence(&Signals {
            name_similarity: 0.33,
            ..perfect
        });
        assert!(weak_name < 90 && weak_name > 50, "{weak_name}");

        let nothing = Signals {
            value_overlap: 0.0,
            name_similarity: 0.0,
            type_match: 0.0,
            cardinality_shape: 0.0,
        };
        assert_eq!(confidence(&nothing), 0);
    }
}
