//! The term catalog and term resolution: a user's words mapped to the entity,
//! column or metric of the semantic model they name.
//!
//! A port of the TypeScript implementation's `src/core/discovery/term-catalog.ts`
//! and `src/core/discovery/term-search.ts`.
//! [`build_term_catalog`] flattens a model into searchable terms, and
//! [`resolve_terms`] ranks them against a query by lexical token overlap,
//! fused by Reciprocal Rank Fusion with the cosine of caller-supplied vectors
//! when the caller gives them.
//! Nothing here computes an embedding: without vectors the ranking is the
//! lexical one.

use std::collections::HashSet;

use super::glossary::js_trim;
use super::semantic::SemanticModel;
use super::signals::{singularize, split_tokens};

/// What a term is, and so what it points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TermKind {
    /// An entity name.
    Entity,
    /// A synonym of an entity, a dimension or a measure.
    Synonym,
    /// A dimension name.
    Dimension,
    /// A measure name.
    Measure,
}

impl TermKind {
    /// `entity`, `synonym`, `dimension` or `measure`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Entity => "entity",
            Self::Synonym => "synonym",
            Self::Dimension => "dimension",
            Self::Measure => "measure",
        }
    }
}

/// The schema object a term resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermTarget {
    /// The entity name.
    pub entity: String,
    /// The bare table name of the entity.
    pub table: String,
    /// The column of a dimension, and `None` otherwise.
    pub column: Option<String>,
    /// The measure name of a measure, and `None` otherwise.
    pub metric: Option<String>,
}

/// One searchable term of the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermEntry {
    /// The searchable surface string: an entity name, a synonym, a dimension
    /// name or a measure name.
    pub term: String,
    /// What the term is.
    pub kind: TermKind,
    /// What the term points at.
    pub target: TermTarget,
    /// The term with a little context, the text an embedding is computed from.
    pub text: String,
}

/// The value of an optional field as the oracle tests it: present and not
/// empty.
fn non_empty(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|value| !value.is_empty())
}

/// Flattens `model` into its searchable terms, per entity in model order: the
/// entity name, its synonyms, then each dimension followed by its synonyms, then
/// each measure followed by its synonyms.
///
/// A dimension synonym or a measure synonym targets its dimension or measure,
/// which is how a business word reaches an opaque column name.
pub fn build_term_catalog(model: &SemanticModel) -> Vec<TermEntry> {
    let mut entries = Vec::new();
    for entity in &model.entities {
        let base = TermTarget {
            entity: entity.name.clone(),
            table: entity.table.clone(),
            column: None,
            metric: None,
        };
        let context = match non_empty(entity.description.as_ref()) {
            Some(description) => format!(" {description}"),
            None => String::new(),
        };

        entries.push(TermEntry {
            term: entity.name.clone(),
            kind: TermKind::Entity,
            target: base.clone(),
            text: js_trim(&format!("{} {}{context}", entity.name, entity.table)).to_string(),
        });
        for synonym in &entity.synonyms {
            entries.push(TermEntry {
                term: synonym.clone(),
                kind: TermKind::Synonym,
                target: base.clone(),
                text: format!("{synonym} {}", entity.name),
            });
        }
        for dimension in &entity.dimensions {
            let target = TermTarget {
                column: Some(dimension.column.clone()),
                ..base.clone()
            };
            entries.push(TermEntry {
                term: dimension.name.clone(),
                kind: TermKind::Dimension,
                target: target.clone(),
                text: format!(
                    "{} {} dimension of {}",
                    dimension.name,
                    dimension.kind.as_str(),
                    entity.name
                ),
            });
            for synonym in dimension.synonyms.iter().flatten() {
                entries.push(TermEntry {
                    term: synonym.clone(),
                    kind: TermKind::Synonym,
                    target: target.clone(),
                    text: format!("{synonym} {} dimension of {}", dimension.name, entity.name),
                });
            }
        }
        for measure in &entity.measures {
            let target = TermTarget {
                metric: Some(measure.name.clone()),
                ..base.clone()
            };
            entries.push(TermEntry {
                term: measure.name.clone(),
                kind: TermKind::Measure,
                target: target.clone(),
                text: format!(
                    "{} {} measure of {}",
                    measure.name,
                    measure.agg.as_str(),
                    entity.name
                ),
            });
            for synonym in measure.synonyms.iter().flatten() {
                entries.push(TermEntry {
                    term: synonym.clone(),
                    kind: TermKind::Synonym,
                    target: target.clone(),
                    text: format!("{synonym} {} measure of {}", measure.name, entity.name),
                });
            }
        }
    }
    entries
}

/// The human-readable pointer of `target`: the metric when it has one, else
/// `table.column` when it has a column, else the table, such as `sum_amount`,
/// `users.plan` or `users`.
pub fn format_target(target: &TermTarget) -> String {
    if let Some(metric) = non_empty(target.metric.as_ref()) {
        return metric.to_string();
    }
    if let Some(column) = non_empty(target.column.as_ref()) {
        return format!("{}.{column}", target.table);
    }
    target.table.clone()
}

/// The options of [`resolve_terms`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolveOptions<'a> {
    /// The vector of the query; fused only together with `entry_vectors`.
    pub query_vector: Option<&'a [f64]>,
    /// One vector per catalog entry, aligned with the catalog; fused only when
    /// there are exactly as many as catalog entries.
    pub entry_vectors: Option<&'a [Vec<f64>]>,
    /// The number of results to return.
    pub k: usize,
    /// The Reciprocal Rank Fusion constant.
    pub rrf_k: f64,
}

impl Default for ResolveOptions<'_> {
    /// No vectors, 5 results and an RRF constant of 60.
    fn default() -> Self {
        Self {
            query_vector: None,
            entry_vectors: None,
            k: 5,
            rrf_k: 60.0,
        }
    }
}

/// A catalog entry [`resolve_terms`] matched, with its fused score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedTerm<'a> {
    /// The catalog entry.
    pub entry: &'a TermEntry,
    /// The fused score, above 0.
    pub score: f64,
}

/// The lowercased, singularized tokens of `value`.
fn token_set(value: &str) -> HashSet<String> {
    split_tokens(value)
        .iter()
        .map(|token| singularize(&token.to_lowercase()))
        .collect()
}

/// How well `query` matches `term`: 1 when both are equal once trimmed and
/// lowercased, otherwise the Jaccard index of their lowercased, singularized
/// tokens, and 0 when either has no token.
pub fn lexical_score(query: &str, term: &str) -> f64 {
    if js_trim(query).to_lowercase() == js_trim(term).to_lowercase() {
        return 1.0;
    }
    let query_tokens = token_set(query);
    let term_tokens = token_set(term);
    if query_tokens.is_empty() || term_tokens.is_empty() {
        return 0.0;
    }
    let intersection = query_tokens
        .iter()
        .filter(|token| term_tokens.contains(*token))
        .count();
    intersection as f64 / (query_tokens.len() + term_tokens.len() - intersection) as f64
}

/// The cosine similarity of `a` and `b` over their common length, and 0 when
/// either has no magnitude there.
fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let mut dot = 0.0;
    let mut norm_a = 0.0;
    let mut norm_b = 0.0;
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        0.0
    } else {
        dot / (norm_a.sqrt() * norm_b.sqrt())
    }
}

/// The rank from 1 of every index whose score is above 0, by score descending
/// and then index ascending; an index without a hit has no rank, so fusion gives
/// it no credit.
fn rank_hits(scores: &[f64]) -> Vec<Option<usize>> {
    let mut hits: Vec<(usize, f64)> = scores
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, score)| *score > 0.0)
        .collect();
    hits.sort_by(|(a_index, a), (b_index, b)| b.total_cmp(a).then(a_index.cmp(b_index)));
    let mut ranks = vec![None; scores.len()];
    for (position, (index, _)) in hits.into_iter().enumerate() {
        if let Some(rank) = ranks.get_mut(index) {
            *rank = Some(position + 1);
        }
    }
    ranks
}

/// The Reciprocal Rank Fusion credit of `rank`, and 0 without a rank.
fn credit(rank: Option<usize>, rrf_k: f64) -> f64 {
    rank.map_or(0.0, |rank| 1.0 / (rrf_k + rank as f64))
}

/// The catalog entries that match `query`, best first, at most `options.k`.
///
/// Each entry scores `1 / (rrf_k + rank)` for its rank among the entries with a
/// positive [`lexical_score`], plus `1 / (rrf_k + rank)` for its rank among the
/// entries with a positive cosine to the query vector when both vectors are
/// given and there is one entry vector per catalog entry.
/// Entries scoring 0 are dropped, and entries with equal scores keep their
/// catalog order.
pub fn resolve_terms<'a>(
    catalog: &'a [TermEntry],
    query: &str,
    options: &ResolveOptions<'_>,
) -> Vec<ResolvedTerm<'a>> {
    let lexical: Vec<f64> = catalog
        .iter()
        .map(|entry| lexical_score(query, &entry.term))
        .collect();
    let lexical_ranks = rank_hits(&lexical);

    let vector_ranks = match (options.query_vector, options.entry_vectors) {
        (Some(query_vector), Some(entry_vectors)) if entry_vectors.len() == catalog.len() => {
            let cosines: Vec<f64> = entry_vectors
                .iter()
                .map(|vector| cosine(query_vector, vector))
                .collect();
            Some(rank_hits(&cosines))
        }
        _ => None,
    };

    let mut scored: Vec<ResolvedTerm<'a>> = catalog
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let mut score = credit(lexical_ranks.get(index).copied().flatten(), options.rrf_k);
            if let Some(ranks) = &vector_ranks {
                score += credit(ranks.get(index).copied().flatten(), options.rrf_k);
            }
            ResolvedTerm { entry, score }
        })
        .filter(|resolved| resolved.score > 0.0)
        .collect();
    // A stable sort, so equal scores keep catalog order as in the oracle.
    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    scored.truncate(options.k);
    scored
}

#[cfg(test)]
mod tests {
    use super::super::glossary::{CONFIDENCE_FLOOR, merge_glossary, parse_glossary};
    use super::super::semantic::{
        Aggregation, DimensionKind, SemanticDimension, SemanticEntity, SemanticMeasure,
    };
    use super::*;

    fn dimension(name: &str, synonyms: Option<Vec<String>>) -> SemanticDimension {
        SemanticDimension {
            name: name.into(),
            column: name.into(),
            kind: DimensionKind::Categorical,
            grain: None,
            values: None,
            description: None,
            synonyms,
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
        synonyms: &[&str],
        dimensions: Vec<SemanticDimension>,
        measures: Vec<SemanticMeasure>,
    ) -> SemanticEntity {
        SemanticEntity {
            name: name.into(),
            table: table.into(),
            description: None,
            synonyms: synonyms.iter().map(|s| (*s).to_string()).collect(),
            dimensions,
            measures,
            belongs_to: Vec::new(),
            has_many: Vec::new(),
            has_one: Vec::new(),
        }
    }

    /// The oracle's `MODEL` of `test/term-search.test.ts`.
    fn model() -> SemanticModel {
        SemanticModel {
            entities: vec![
                SemanticEntity {
                    has_many: vec!["Payment".into()],
                    ..entity(
                        "User",
                        "users",
                        &["users", "customer"],
                        vec![dimension("plan", None)],
                        vec![measure("users", "users_count", Aggregation::Count, None)],
                    )
                },
                SemanticEntity {
                    belongs_to: vec!["User".into()],
                    ..entity(
                        "Payment",
                        "payments",
                        &["payments"],
                        Vec::new(),
                        vec![measure(
                            "payments",
                            "sum_amount",
                            Aggregation::Sum,
                            Some("amount"),
                        )],
                    )
                },
            ],
        }
    }

    fn terms(resolved: &[ResolvedTerm<'_>]) -> Vec<String> {
        resolved.iter().map(|r| r.entry.term.clone()).collect()
    }

    /// Oracle: "buildTermCatalog flattens entities, synonyms, dimensions,
    /// measures".
    #[test]
    fn build_term_catalog_flattens_entities_synonyms_dimensions_measures() {
        let catalog = build_term_catalog(&model());
        let kinds: Vec<String> = catalog
            .iter()
            .map(|e| format!("{}:{}", e.kind.as_str(), e.term))
            .collect();
        assert!(kinds.contains(&"entity:User".to_string()));
        assert!(kinds.contains(&"synonym:customer".to_string()));
        assert!(kinds.contains(&"dimension:plan".to_string()));
        assert!(kinds.contains(&"measure:sum_amount".to_string()));

        let plan = catalog.iter().find(|e| e.term == "plan").unwrap();
        assert_eq!(format_target(&plan.target), "users.plan");
        let sum = catalog.iter().find(|e| e.term == "sum_amount").unwrap();
        assert_eq!(format_target(&sum.target), "sum_amount");
    }

    #[test]
    fn the_catalog_has_the_oracle_order_and_texts() {
        let mut model = model();
        model.entities[0].description = Some("A person.".into());
        model.entities[0].dimensions[0].synonyms = Some(vec!["tier".into()]);
        model.entities[1].measures[0].synonyms = Some(vec!["revenue".into()]);
        let catalog = build_term_catalog(&model);
        let rows: Vec<(&str, &str, String, &str)> = catalog
            .iter()
            .map(|e| {
                (
                    e.kind.as_str(),
                    e.term.as_str(),
                    format_target(&e.target),
                    e.text.as_str(),
                )
            })
            .collect();
        let expected: Vec<(&str, &str, String, &str)> = vec![
            ("entity", "User", "users".into(), "User users A person."),
            ("synonym", "users", "users".into(), "users User"),
            ("synonym", "customer", "users".into(), "customer User"),
            (
                "dimension",
                "plan",
                "users.plan".into(),
                "plan categorical dimension of User",
            ),
            (
                "synonym",
                "tier",
                "users.plan".into(),
                "tier plan dimension of User",
            ),
            (
                "measure",
                "users_count",
                "users_count".into(),
                "users_count count measure of User",
            ),
            ("entity", "Payment", "payments".into(), "Payment payments"),
            ("synonym", "payments", "payments".into(), "payments Payment"),
            (
                "measure",
                "sum_amount",
                "sum_amount".into(),
                "sum_amount sum measure of Payment",
            ),
            (
                "synonym",
                "revenue",
                "sum_amount".into(),
                "revenue sum_amount measure of Payment",
            ),
        ];
        assert_eq!(rows, expected);
        let tier = &catalog[4].target;
        assert_eq!(tier.entity, "User");
        assert_eq!(tier.column.as_deref(), Some("plan"));
        assert_eq!(tier.metric, None);
    }

    #[test]
    fn format_target_treats_an_empty_metric_or_column_as_absent() {
        let target = TermTarget {
            entity: "User".into(),
            table: "users".into(),
            column: Some(String::new()),
            metric: Some(String::new()),
        };
        assert_eq!(format_target(&target), "users");
        let column = TermTarget {
            column: Some("plan".into()),
            ..target
        };
        assert_eq!(format_target(&column), "users.plan");
    }

    /// Oracle: "lexicalScore is 1 on exact match and rewards token overlap".
    #[test]
    fn lexical_score_is_1_on_exact_match_and_rewards_token_overlap() {
        assert_eq!(lexical_score("plan", "plan"), 1.0);
        assert_eq!(lexical_score("USERS", "users"), 1.0);
        assert!(lexical_score("sum amount", "sum_amount") > 0.0);
        assert_eq!(lexical_score("zzz", "plan"), 0.0);
    }

    #[test]
    fn lexical_score_is_the_jaccard_index_of_singularized_tokens() {
        assert_eq!(lexical_score(" Plan ", "plan"), 1.0);
        // Equal token sets after singularizing, though the strings differ.
        assert_eq!(lexical_score("order items", "order_item"), 1.0);
        assert_eq!(lexical_score("sum amounts", "sum_amount_total"), 2.0 / 3.0);
        assert_eq!(lexical_score("customers", "customer"), 1.0);
        assert_eq!(lexical_score("customerName", "customer"), 0.5);
    }

    #[test]
    fn lexical_score_is_0_when_either_token_set_is_empty() {
        assert_eq!(lexical_score("--", "plan"), 0.0);
        assert_eq!(lexical_score("plan", "  "), 0.0);
        assert_eq!(lexical_score("?", "!"), 0.0);
        // Equal once trimmed, so the exact-match rule applies first.
        assert_eq!(lexical_score("!", " ! "), 1.0);
    }

    /// Oracle: "resolveTerms (lexical only) maps a synonym to its entity".
    #[test]
    fn resolve_terms_lexical_only_maps_a_synonym_to_its_entity() {
        let catalog = build_term_catalog(&model());
        let resolved = resolve_terms(&catalog, "customers", &ResolveOptions::default());
        assert_eq!(resolved[0].entry.target.entity, "User");
    }

    /// Oracle: "resolveTerms fuses vectors so a semantic hit outranks lexical".
    #[test]
    fn resolve_terms_fuses_vectors_so_a_semantic_hit_outranks_lexical() {
        let catalog = build_term_catalog(&model());
        let sum_index = catalog.iter().position(|e| e.term == "sum_amount").unwrap();
        let entry_vectors: Vec<Vec<f64>> = (0..catalog.len())
            .map(|i| {
                if i == sum_index {
                    vec![1.0, 0.0]
                } else {
                    vec![0.0, 1.0]
                }
            })
            .collect();
        let query_vector = [1.0, 0.0];
        let options = ResolveOptions {
            query_vector: Some(&query_vector),
            entry_vectors: Some(&entry_vectors),
            ..ResolveOptions::default()
        };
        let resolved = resolve_terms(&catalog, "revenue", &options);
        assert_eq!(resolved[0].entry.term, "sum_amount");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].score, 1.0 / 61.0);
    }

    #[test]
    fn a_query_without_overlap_resolves_to_nothing() {
        let catalog = build_term_catalog(&model());
        assert!(resolve_terms(&catalog, "revenue", &ResolveOptions::default()).is_empty());
        assert!(resolve_terms(&catalog, "", &ResolveOptions::default()).is_empty());
    }

    #[test]
    fn lexical_scores_are_ranked_and_scored_by_reciprocal_rank() {
        let catalog = build_term_catalog(&model());
        let resolved = resolve_terms(&catalog, "users", &ResolveOptions::default());
        // The entity, whose singular token matches, and the exact synonym score
        // 1 and rank in catalog order, then the count measure at 1/2.
        assert_eq!(terms(&resolved), ["User", "users", "users_count"]);
        let scores: Vec<f64> = resolved.iter().map(|r| r.score).collect();
        assert_eq!(scores, [1.0 / 61.0, 1.0 / 62.0, 1.0 / 63.0]);
    }

    /// Seven entities each with a `<name>_count` measure, all matching `count`.
    fn counts() -> Vec<TermEntry> {
        let entities = ["a", "b", "c", "d", "e", "f", "g"]
            .iter()
            .map(|table| {
                let name = format!("{table}_count");
                entity(
                    &table.to_uppercase(),
                    table,
                    &[],
                    Vec::new(),
                    vec![measure(table, &name, Aggregation::Count, None)],
                )
            })
            .collect();
        build_term_catalog(&SemanticModel { entities })
    }

    #[test]
    fn resolve_terms_keeps_the_top_k() {
        let catalog = counts();
        let all = resolve_terms(
            &catalog,
            "count",
            &ResolveOptions {
                k: usize::MAX,
                ..ResolveOptions::default()
            },
        );
        assert_eq!(all.len(), 7);
        let default = resolve_terms(&catalog, "count", &ResolveOptions::default());
        assert_eq!(
            terms(&default),
            ["a_count", "b_count", "c_count", "d_count", "e_count"]
        );
        let two = resolve_terms(
            &catalog,
            "count",
            &ResolveOptions {
                k: 2,
                ..ResolveOptions::default()
            },
        );
        assert_eq!(terms(&two), ["a_count", "b_count"]);
        let none = resolve_terms(
            &catalog,
            "count",
            &ResolveOptions {
                k: 0,
                ..ResolveOptions::default()
            },
        );
        assert!(none.is_empty());
    }

    #[test]
    fn equal_fused_scores_keep_catalog_order() {
        let catalog = build_term_catalog(&SemanticModel {
            entities: vec![entity(
                "Sale",
                "sales",
                &[],
                vec![dimension("order", None), dimension("order item", None)],
                Vec::new(),
            )],
        });
        let terms_in_catalog: Vec<&str> = catalog.iter().map(|e| e.term.as_str()).collect();
        assert_eq!(terms_in_catalog, ["Sale", "order", "order item"]);
        // `order item` is first lexically and second by vector, `order` the
        // other way round, so both fuse to 1/61 + 1/62 and keep catalog order;
        // `Sale` has neither a token nor a vector hit.
        let entry_vectors = vec![vec![0.0, 0.0], vec![1.0, 0.0], vec![1.0, 1.0]];
        let query_vector = [1.0, 0.0];
        let options = ResolveOptions {
            query_vector: Some(&query_vector),
            entry_vectors: Some(&entry_vectors),
            ..ResolveOptions::default()
        };
        let resolved = resolve_terms(&catalog, "order item", &options);
        assert_eq!(terms(&resolved), ["order", "order item"]);
        assert_eq!(resolved[0].score, resolved[1].score);
        assert_eq!(resolved[0].score, 1.0 / 61.0 + 1.0 / 62.0);
    }

    #[test]
    fn misaligned_vectors_fall_back_to_the_lexical_ranking() {
        let catalog = build_term_catalog(&model());
        let lexical = resolve_terms(&catalog, "users", &ResolveOptions::default());
        let query_vector = [1.0, 0.0];
        let short: Vec<Vec<f64>> = vec![vec![1.0, 0.0]; catalog.len() - 1];
        let long: Vec<Vec<f64>> = vec![vec![1.0, 0.0]; catalog.len() + 1];
        for entry_vectors in [&short, &long] {
            let options = ResolveOptions {
                query_vector: Some(&query_vector),
                entry_vectors: Some(entry_vectors),
                ..ResolveOptions::default()
            };
            assert_eq!(resolve_terms(&catalog, "users", &options), lexical);
        }
        let aligned: Vec<Vec<f64>> = vec![vec![1.0, 0.0]; catalog.len()];
        let without_query = ResolveOptions {
            entry_vectors: Some(&aligned),
            ..ResolveOptions::default()
        };
        assert_eq!(resolve_terms(&catalog, "users", &without_query), lexical);
        let without_entries = ResolveOptions {
            query_vector: Some(&query_vector),
            ..ResolveOptions::default()
        };
        assert_eq!(resolve_terms(&catalog, "users", &without_entries), lexical);
    }

    #[test]
    fn a_zero_vector_gives_no_vector_credit() {
        let catalog = build_term_catalog(&model());
        let lexical = resolve_terms(&catalog, "users", &ResolveOptions::default());
        let zeros: Vec<Vec<f64>> = vec![vec![0.0, 0.0]; catalog.len()];
        let query_vector = [1.0, 0.0];
        let options = ResolveOptions {
            query_vector: Some(&query_vector),
            entry_vectors: Some(&zeros),
            ..ResolveOptions::default()
        };
        assert_eq!(resolve_terms(&catalog, "users", &options), lexical);
    }

    /// Oracle (`test/glossary.test.ts`): "a business word resolves to an opaque
    /// measure only once the glossary is applied".
    #[test]
    fn a_business_word_resolves_to_an_opaque_measure_only_once_the_glossary_is_applied() {
        let model = SemanticModel {
            entities: vec![entity(
                "User",
                "users",
                &["users"],
                vec![dimension("plan", None)],
                vec![
                    measure("users", "users_count", Aggregation::Count, None),
                    measure("users", "sum_amt_c", Aggregation::Sum, Some("amt_c")),
                ],
            )],
        };
        let bare_catalog = build_term_catalog(&model);
        let bare = resolve_terms(&bare_catalog, "net revenue", &ResolveOptions::default());
        assert!(
            bare.is_empty(),
            "sum_amt_c shares no token with 'net revenue'"
        );

        let entries = parse_glossary(
            r#"[{"term": "revenue", "definition": "Money billed.", "synonyms": ["net revenue"],
                "mapsTo": {"table": "users", "column": "amt_c"}, "confidence": 0.9}]"#,
        );
        let merged = merge_glossary(&model, &entries, CONFIDENCE_FLOOR);
        let catalog = build_term_catalog(&merged.model);
        let hits = resolve_terms(&catalog, "net revenue", &ResolveOptions::default());
        assert!(!hits.is_empty(), "the glossary synonym must be searchable");
        assert_eq!(format_target(&hits[0].entry.target), "sum_amt_c");
        assert_eq!(hits[0].entry.kind, TermKind::Synonym);
    }
}
