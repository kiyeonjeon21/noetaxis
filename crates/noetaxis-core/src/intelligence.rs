//! The intelligence engine: column profiling, relationship discovery, the
//! semantic model and its curation, term resolution, metric compilation and the
//! engine evaluation.
//!
//! It is a port of the TypeScript implementation's profiling
//! (`src/engine/duckdb/profile.ts`), relationship discovery
//! (`src/core/discovery/signals.ts` and `relationships.ts`), semantic model
//! (`semantic-model.ts`), curation (`verdicts.ts` and `glossary.ts`), term
//! catalog and resolution (`term-catalog.ts` and `term-search.ts`) and metric
//! compiler (`compile-metric.ts`), written against the
//! [`Connection`](crate::Connection) trait and Arrow only, so it runs on any
//! connector and links no database engine; see ADR 0010.
//!
//! That implementation, "the oracle" in this module and its submodules, is
//! retired: its files are at the git tag `typescript-final`; see ADR 0026.
//!
//! - [`profile`](mod@profile): [`profile()`], [`profile_tables`] and
//!   [`profile_table`] read the row count of each table and, per column, its
//!   kind, null count, null percent, distinct count, minimum, maximum, average
//!   and top values, within a row budget and marked with their
//!   [`Exactness`], and report what they cannot read as observations.
//! - [`relationships`]: [`discover_relationships`] reports the foreign keys
//!   the source declares and infers foreign-key edges between profiled tables,
//!   each with its [`RelationshipKind`], [`Provenance`] and observation time.
//! - [`semantic`]: [`build_semantic_model`] rolls tables, their profiles and
//!   their relationships into named entities with dimensions, measures and
//!   associations.
//! - [`verdicts`]: [`parse_verdicts`] reads a verdicts document and
//!   [`apply_verdicts`] drops rejected relationships and upserts overrides.
//! - [`glossary`]: [`parse_glossary`] and [`parse_glossary_document`] read
//!   business terms and [`merge_glossary`] grounds them on the model as
//!   descriptions and synonyms.
//! - [`prepare()`]: all of the above on one connection, in the oracle's order.
//! - [`terms`]: [`build_term_catalog`] flattens the model into searchable terms
//!   and [`resolve_terms`] ranks them against a user's words.
//! - [`metric`]: [`compile_metric`] compiles a measure with dimensions and
//!   filters to one SQL query, or refuses it.
//! - [`eval`]: [`parse_cases`] reads an engine evaluation case file,
//!   [`grade`] grades its cases against the relationships and the model as the
//!   oracle's `src/evals/run-engine.ts` does, and [`summary_line`] summarizes
//!   the result.
//! - [`signals`]: the pure scoring functions discovery uses.
//! - [`kind`]: the [`ColumnKind`] of a column, from its Arrow type.
//! - [`sql`]: the statements profiling and discovery send, in the dialect of
//!   the connection.
//!
//! The semantic model, its curation, term resolution, metric compilation and
//! grading are pure: they send no statement and name tables by their bare name, as
//! [`TableId::name`](crate::TableId::name) gives it.
//!
//! # SQL
//!
//! The engine reads tables and columns with
//! [`Connection::discover`](crate::Connection::discover) and sends every
//! statement through [`Connection::execute`](crate::Connection::execute) with
//! the caller's [`QueryOptions`](crate::QueryOptions), so every limit applies to
//! each statement.
//! Every statement is one SELECT in this subset: `COUNT(*)`, `COUNT(column)`,
//! `COUNT(DISTINCT ...)`, `MIN`, `MAX`, `AVG`, `CAST(... AS ...)`,
//! `CASE WHEN`, `WHERE ... IS NOT NULL`, `GROUP BY`, `ORDER BY`, `LIMIT`,
//! `SELECT DISTINCT`, a `LEFT JOIN` of a derived table, a derived table in
//! `FROM`, scalar subqueries, and the sampling clause of the dialect:
//! PostgreSQL's `TABLESAMPLE BERNOULLI(...) REPEATABLE(...)` and DuckDB's
//! `USING SAMPLE reservoir(... ROWS) REPEATABLE (...)`.
//! Every identifier is double-quoted with embedded double quotes doubled, and
//! every table is referenced with its schema, as `"main"."users"`.
//! The one exception is PostgreSQL's row estimate, which reads
//! `pg_catalog.pg_class` joined to `pg_catalog.pg_namespace` and names the
//! schema and the table as string literals, with embedded single quotes
//! doubled.
//!
//! Per table, a bounded count gives the row count, up to the row budget plus
//! one (see [Row budget](#row-budget-and-exactness)), and the result schema of
//! a columns statement gives the columns and their Arrow types.
//! Per column, one statement gives the null count and the distinct count; then a
//! numeric column gets `MIN`, `MAX` and `AVG`, a date column gets `MIN` and `MAX`
//! cast to text by the engine, and a boolean, text or other column gets its
//! five most frequent values cast to text, by count descending and then value
//! ascending.
//! Discovery sends one value-overlap statement per declared foreign key and
//! per candidate pair, with both sides cast to text and each side reading the
//! rows its profile describes: the whole table, or the sample of a table over
//! the budget.
//!
//! ## Dialects
//!
//! The connection names the SQL it speaks with
//! [`Connection::dialect`](crate::Connection::dialect), and [`sql`] writes each
//! statement for that [`SqlDialect`](crate::SqlDialect); the engine names no
//! engine crate and no connector.
//!
//! - **Generic and DuckDB**: the statements of the TypeScript implementation.
//!   The columns statement is `SELECT * FROM <table> LIMIT 0`, and text casts are
//!   `CAST(... AS VARCHAR)`.
//! - **PostgreSQL**: as Generic, except that the average is
//!   `CAST(AVG(...) AS DOUBLE PRECISION)`, since PostgreSQL averages as
//!   `numeric`, which arrives as text; the minimum and maximum of a decimal
//!   column are cast to text, as the server writes them; and the top values are
//!   compared with `COLLATE "C"`, byte by byte as the other engines compare them,
//!   whatever the database's collation is.
//! - **SQLite**: SQLite types values rather than columns, so the columns
//!   statement returns one row with the first non-null value of every column
//!   discovery lists, `SELECT (SELECT "c" FROM <table> WHERE "c" IS NOT NULL
//!   LIMIT 1) AS "c", ...`, and the connector types each column by that value's
//!   storage class.
//!   A column with no non-null value is typed as the connector types an empty
//!   result: `Float64`, of kind `numeric`, when it is declared with a
//!   fractional numeric type, and `Null`, of kind `other`, otherwise.
//!   Text casts are `CAST(... AS TEXT)`, and a BLOB value is written as its
//!   hexadecimal digits with `hex()`, so no text that is not valid UTF-8 reaches
//!   the connector.
//!
//! # Row budget and exactness
//!
//! [`ProfileOptions::row_budget`], [`DEFAULT_ROW_BUDGET`] rows by default, is
//! the most rows profiling reads from one table.
//! Per table, the first statement is the bounded count
//! `SELECT COUNT(*) AS row_count FROM (SELECT 1 AS present FROM <table> LIMIT
//! <budget + 1>) AS bounded`, which never reads more than one row past the
//! budget.
//!
//! - **At or under the budget**, the table is read whole with the statements
//!   above: the row count and every statistic are [`Exactness::Exact`], and
//!   the profile has no sample.
//! - **Over the budget**, every later statement about the table reads a sample
//!   of at most the budget's rows, the derived table
//!   `(SELECT * FROM <table> <clause>) AS sampled` in place of the table, where
//!   the dialect writes the clause ([`sql::sampling`]):
//!   - PostgreSQL first reads the server's estimate of the row count,
//!     `pg_class.reltuples` of an ordinary table or a materialized view, and
//!     with a positive estimate samples with
//!     `TABLESAMPLE BERNOULLI(<budget * 100 / estimate, at most 100>)
//!     REPEATABLE(1) LIMIT <budget>`; without one, as for a table never
//!     analyzed or a view, it reads `LIMIT <budget>`.
//!   - DuckDB samples with `USING SAMPLE reservoir(<budget> ROWS) REPEATABLE
//!     (1)`.
//!   - SQLite and the generic dialect read `LIMIT <budget>`, the first rows the
//!     engine returns.
//!
//!   The row count is [`Exactness::Estimated`]: the engine's estimate when it is
//!   above the budget, and otherwise the budget plus one, a lower bound.
//!   The sample size is counted on the sample with `SELECT COUNT(*)`, every
//!   column statistic is [`Exactness::Sampled`] and describes the sample
//!   unscaled, and the null percent divides by the sample size.
//!
//! No statement names a table over the budget except its bounded count, its
//! row estimate and statements that read its sample, including the overlap
//! statements of discovery.
//! Discovery compares a sampled column's distinct count with the sample size
//! to decide whether it is unique.
//! [`TableProfile::scope`] gives the rows a profile describes, the whole table
//! or its sample, for the statements that read the table after profiling.
//!
//! # Declared and inferred relationships
//!
//! [`discover_relationships`] reads the foreign-key constraints of the tables
//! it is given.
//! A foreign key of one column between two profiled tables is a relationship
//! of kind [`RelationshipKind::Declared`] with the provenance
//! [`Provenance::Constraint`] and its constraint name: its confidence is the
//! constant [`DECLARED_CONFIDENCE`], 100, never the weighted sum below; its
//! cardinality is one-to-one exactly when the foreign column is unique; its
//! four signals are measured as evidence; and it passes through none of the
//! floors, the pruning, the best-target selection and the dedupe of inference.
//! Inference runs as before beside it, with the kind
//! [`RelationshipKind::Inferred`] and the provenance [`Provenance::Inference`],
//! reusing the overlap measured for a declared key; then an inferred edge
//! between the two columns of a declared key, in either direction, is dropped,
//! so no column pair is reported twice.
//! A verdicts override is inferred, with the provenance
//! [`Provenance::Override`].
//! Every relationship carries the observation time its caller gives.
//!
//! # Column kind
//!
//! The kind is a function of the column's Arrow
//! [`DataType`](crate::DataType), never of its declared type text:
//!
//! | Arrow type | Kind |
//! | --- | --- |
//! | integers, `Float16`, `Float32`, `Float64`, `Decimal32` to `Decimal256` | `numeric` |
//! | `Date32`, `Date64`, `Timestamp`, `Time32`, `Time64`, `Duration`, `Interval` | `date` |
//! | `Boolean` | `boolean` |
//! | `Utf8`, `LargeUtf8`, `Utf8View` | `text` |
//! | anything else | `other` |
//!
//! # Arithmetic
//!
//! Ratios are computed here in the order of the TypeScript implementation:
//! `null_percent` is `(null_count / row_count) * 100`, and 0 for an empty table,
//! with the sample size in place of the row count for a sampled table;
//! the value overlap is `matched / distinct`, and 0 when the foreign column has
//! no non-null value.
//! The confidence is `0.55 * value_overlap + 0.25 * name_similarity +
//! 0.1 * type_match + 0.1 * cardinality_shape`, added left to right, times 100,
//! rounded half away from zero ([`f64::round`]); for these non-negative values
//! that equals JavaScript's `Math.round`.
//!
//! # Errors and observations
//!
//! Profiling reports what it cannot read as an
//! [`Observation`] of its [`ProfileReport`] instead of failing the run:
//!
//! - [`Error::PermissionDenied`](crate::Error::PermissionDenied) of any statement
//!   of a table, as PostgreSQL reports a table the role may not read, gives one
//!   table observation of kind [`ObservationKind::PermissionDenied`] and no
//!   profile for the table.
//! - [`Error::TypeMismatch`](crate::Error::TypeMismatch) or
//!   [`Error::Conversion`](crate::Error::Conversion) of a statement of one
//!   column, such as `COUNT(DISTINCT ...)` on a PostgreSQL `json` column, which
//!   has no equality operator, or a SQLite text value that is not valid UTF-8,
//!   gives a column observation of kind [`ObservationKind::ColumnSkipped`], and
//!   the column is left out of the table's `columns`; its `column_count` stays
//!   the table's column count.
//! - When the columns statement itself fails with
//!   [`Error::Conversion`](crate::Error::Conversion), each column discovery
//!   lists is read on its own with [`sql::column_probe`], and each one that
//!   fails with a type mismatch or a conversion error gives a column
//!   observation.
//!
//! Any other error ends the run, of a column's statement too: an
//! [`Error::Query`](crate::Error::Query) may report a resource the session ran
//! out of, such as DuckDB's memory limit or PostgreSQL's insufficient
//! resources (SQLSTATE class 53) and program limits (class 54), and a limit the
//! user set is never turned into a partial profile.
//!
//! The reason of an observation is the engine's message, which never holds a
//! location or a credential.
//!
//! Discovery reports what it cannot report as an observation of its
//! [`Discovery`]: a declared foreign key of more than one column
//! ([`ObservationKind::CompositeForeignKey`]), a declared foreign key whose
//! table or column, on either side, has no profile
//! ([`ObservationKind::ForeignKeyUnprofiled`]), and a profiled table whose
//! bare name an earlier profiled table has
//! ([`ObservationKind::AmbiguousTableName`]), since relationship keys name
//! tables by their bare name.
//! Tables and profiles of more than one source are refused before any
//! statement with [`Error::Routing`](crate::Error::Routing), whose message
//! starts with [`CROSS_SOURCE_REFUSAL`]: cross-source discovery is out of scope
//! until Phase 8.
//!
//! Every other error of `discover`, of `execute` and of every batch of a result
//! stream is returned unchanged, so [`Error::Timeout`](crate::Error::Timeout),
//! [`Error::RowLimit`](crate::Error::RowLimit) and
//! [`Error::Cancelled`](crate::Error::Cancelled) end the run as the connector
//! reported them, as does a query error of the row count or the columns
//! statement and every error of relationship discovery.
//! No statistic or overlap is ever replaced by zero or `None` because a
//! statement failed, unlike in the TypeScript implementation: a column is
//! either profiled whole or left out with an observation.
//! A result value of an Arrow type that cannot be read as the expected kind of
//! value is [`Error::Conversion`](crate::Error::Conversion).
//!
//! # Oracle tests not ported
//!
//! Every test of `test/semantic.test.ts`, `test/verdicts.test.ts`,
//! `test/glossary.test.ts`, `test/term-search.test.ts` and
//! `test/compile-metric.test.ts` is ported beside the code it covers, its Rust
//! name or doc comment citing the oracle title, except these, whose features are
//! out of scope for the engine:
//!
//! - `renderSemanticYaml emits entities with synonyms and associations` and
//!   `renderSemanticYaml emits dimensions and measures as compact flow maps`:
//!   rendering `semantic-model.yaml`.
//! - `buildAskContext surfaces dimensions and measures for grounding`,
//!   `buildAskContext includes the business entities block` and `the grounding
//!   context surfaces glossary descriptions and synonyms`: the grounding context
//!   of `ask` and the agent loop.
//! - The context half of `measures carry the grain they are valid at, and the
//!   context warns about it`, for the same reason; its grain half is ported in
//!   [`semantic`].
//! - `loadDoc reads text formats`, `loadDoc rejects spreadsheets with a CSV hint`
//!   and `loadDoc rejects unsupported types`: reading glossary source documents
//!   for the LLM-driven `enrich` command.
//! - `runEnrich builds the model, applies extracted terms, and writes
//!   glossary.json`: the `enrich` command, its LLM extraction and its
//!   `.datactx/glossary.json` cache file.
//! - The `.datactx/glossary.json` part of `prepareDataset applies glossary.json
//!   as curation, like verdicts.json`: reading curation from the `.datactx`
//!   cache; its assertion that the glossary is applied after the model is built
//!   is ported as a test of [`prepare()`].

pub mod eval;
pub mod glossary;
pub mod kind;
pub mod metric;
pub mod profile;
pub mod relationships;
pub mod semantic;
pub mod signals;
pub mod sql;
pub mod terms;
pub mod verdicts;

pub use eval::{
    CaseResult, EngineCase, MetricCase, Outcome, SuiteReport, grade, parse_cases, summary_line,
};
pub use glossary::{
    AppliedChange, AppliedField, CONFIDENCE_FLOOR as GLOSSARY_CONFIDENCE_FLOOR, GlossaryEntry,
    GlossaryMapping, MergedGlossary, merge_glossary, parse_glossary, parse_glossary_document,
};
pub use kind::ColumnKind;
pub use metric::{CompileResult, FilterValue, MetricFilter, MetricRequest, compile_metric};
pub use profile::{
    ColumnExactness, ColumnProfile, DEFAULT_ROW_BUDGET, Exactness, Observation, ObservationKind,
    ProfileOptions, ProfileReport, Scalar, TableProfile, TopValue, profile, profile_table,
    profile_tables,
};
pub use relationships::{
    CONFIDENCE_FLOOR, CROSS_SOURCE_REFUSAL, Cardinality, DECLARED_CONFIDENCE, Discovery, Endpoint,
    Provenance, Relationship, RelationshipKind, discover_relationships, measure_value_overlap,
    relationship_key,
};
pub use semantic::{
    Aggregation, DimensionKind, SemanticDimension, SemanticEntity, SemanticMeasure, SemanticModel,
    TimeGrain, build_semantic_model, entity_name,
};
pub use signals::Signals;
pub use terms::{
    ResolveOptions, ResolvedTerm, TermEntry, TermKind, TermTarget, build_term_catalog,
    format_target, lexical_score, resolve_terms,
};
pub use verdicts::{
    CuratedRelationships, CurationSummary, OverrideEndpoint, OverrideRelationship, ParsedVerdicts,
    Verdict, VerdictsDocument, apply_verdicts, parse_verdicts,
};

/// The user curation [`prepare()`] applies.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Curation {
    /// The verdicts document, with its overrides resolved to the tables of the
    /// source by [`ParsedVerdicts::resolve`], applied to the inferred
    /// relationships before the model is built.
    pub verdicts: Option<VerdictsDocument>,
    /// The glossary entries, merged into the model after it is built with
    /// [`GLOSSARY_CONFIDENCE_FLOOR`].
    pub glossary: Vec<GlossaryEntry>,
}

/// Everything [`prepare()`] derives from a source.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// The profile of every table that could be read, in the given order.
    pub profiles: Vec<TableProfile>,
    /// What profiling could not read, see [`ProfileReport::observations`],
    /// then what discovery could not report, see [`Discovery::observations`].
    pub observations: Vec<Observation>,
    /// The declared and inferred relationships after the verdicts are applied.
    pub relationships: Vec<Relationship>,
    /// The semantic model, with the glossary merged.
    pub model: SemanticModel,
    /// What the verdicts changed.
    pub summary: CurationSummary,
    /// What the glossary changed.
    pub applied: Vec<AppliedChange>,
}

/// Profiles `tables`, discovers their relationships, applies the verdicts of
/// `curation`, builds the semantic model and merges the glossary of `curation`,
/// in that order, which is the order of the oracle's `prepareDataset` that
/// `docs/migration/datactx-format.md` documents under "Order of application":
///
/// 1. [`profile_tables`] profiles every table in the given order, within the
///    row budget of `profile_options`.
/// 2. [`discover_relationships`] reports the declared foreign keys and infers
///    the relationships between the tables that have a profile, stamped with
///    `observed_at`.
/// 3. [`apply_verdicts`] drops the rejected relationships and upserts the
///    overrides, so verdicts act before the model is derived.
/// 4. [`build_semantic_model`] builds the model from the table names in the
///    given order, the curated relationships and the profiles.
/// 5. [`merge_glossary`] grounds the glossary on that model with
///    [`GLOSSARY_CONFIDENCE_FLOOR`], so the glossary acts after it.
///
/// Every statement runs on `connection` with `options`, and every connector
/// error that is not an observation is returned unchanged; see the
/// [`intelligence`](self) module.
/// The overrides of `curation` are already resolved to tables, so a caller that
/// reads a verdicts document resolves it against the tables of the source with
/// [`ParsedVerdicts::resolve`] before it calls this, and can name the document
/// in the error of an override that names no table of the source.
pub fn prepare<'a>(
    connection: &mut (impl crate::Connection + ?Sized),
    tables: impl IntoIterator<Item = &'a crate::TableMetadata>,
    options: &crate::QueryOptions,
    profile_options: &ProfileOptions,
    curation: &Curation,
    observed_at: std::time::SystemTime,
) -> crate::Result<Prepared> {
    let tables: Vec<&crate::TableMetadata> = tables.into_iter().collect();
    let ProfileReport {
        profiles,
        mut observations,
    } = profile_tables(connection, tables.iter().copied(), options, profile_options)?;
    let discovery = discover_relationships(
        connection,
        tables.iter().copied(),
        &profiles,
        options,
        observed_at,
    )?;
    observations.extend(discovery.observations);
    let curated = apply_verdicts(&discovery.relationships, curation.verdicts.as_ref());
    let model = build_semantic_model(
        tables.iter().map(|table| table.id.name()),
        &curated.relationships,
        Some(&profiles),
    );
    let merged = merge_glossary(&model, &curation.glossary, GLOSSARY_CONFIDENCE_FLOOR);

    Ok(Prepared {
        profiles,
        observations,
        relationships: curated.relationships,
        model: merged.model,
        summary: curated.summary,
        applied: merged.applied,
    })
}

/// An engine-free connection that answers the statements of a test from a table
/// of exact statement texts, and fails a chosen statement on request.
#[cfg(test)]
mod stub {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use arrow_schema::SchemaRef;

    use crate::capability::{Capabilities, Capability};
    use crate::connector::{CancelHandle, Connection, SqlDialect};
    use crate::error::{Error, Result};
    use crate::ident::{SchemaId, SourceId};
    use crate::metadata::{ColumnMetadata, SchemaMetadata, SourceMetadata, TableMetadata};
    use crate::stream::{MemoryStream, QueryOptions, RecordBatchStream};

    /// Where a statement fails.
    #[derive(Debug, Clone, Copy)]
    pub(super) enum FailAt {
        /// `execute` itself returns the error.
        Execute,
        /// `execute` succeeds and the stream yields its rows, then the error.
        Stream,
    }

    /// The error a statement fails with.
    #[derive(Debug, Clone, Copy)]
    pub(super) enum FailWith {
        Timeout,
        Cancelled,
        RowLimit,
        /// [`Error::PermissionDenied`], as PostgreSQL reports a table the role
        /// may not read.
        PermissionDenied,
        /// [`Error::TypeMismatch`], as PostgreSQL reports an aggregate a
        /// column's type has no operator for.
        TypeMismatch,
        /// [`Error::Query`], as DuckDB reports a statement that ran out of its
        /// memory limit.
        Query,
        /// [`Error::Conversion`], as a connector reports a value it cannot
        /// read.
        Conversion,
    }

    /// A failure of one statement.
    #[derive(Debug, Clone, Copy)]
    pub(super) struct Failure {
        at: FailAt,
        with: FailWith,
    }

    impl Failure {
        /// Every combination of where and how a statement fails with an error
        /// that ends the run.
        pub(super) const ALL: [Self; 8] = [
            Self::new(FailAt::Execute, FailWith::Timeout),
            Self::new(FailAt::Execute, FailWith::Cancelled),
            Self::new(FailAt::Execute, FailWith::RowLimit),
            Self::new(FailAt::Execute, FailWith::Query),
            Self::new(FailAt::Stream, FailWith::Timeout),
            Self::new(FailAt::Stream, FailWith::Cancelled),
            Self::new(FailAt::Stream, FailWith::RowLimit),
            Self::new(FailAt::Stream, FailWith::Query),
        ];

        pub(super) const fn new(at: FailAt, with: FailWith) -> Self {
            Self { at, with }
        }

        fn error(self) -> Error {
            match self.with {
                FailWith::Timeout => Error::Timeout {
                    timeout: Duration::from_millis(250),
                },
                FailWith::Cancelled => Error::Cancelled,
                FailWith::RowLimit => Error::RowLimit { max_rows: 3 },
                FailWith::PermissionDenied => Error::PermissionDenied {
                    message: DENIED.to_string(),
                    source: None,
                },
                FailWith::TypeMismatch => Error::TypeMismatch {
                    message: UNSUPPORTED.to_string(),
                    source: None,
                },
                FailWith::Query => Error::Query {
                    message: OUT_OF_MEMORY.to_string(),
                    source: None,
                },
                FailWith::Conversion => Error::conversion("value", "invalid UTF-8"),
            }
        }

        /// Whether `error` is exactly the error this failure raises.
        pub(super) fn produced(self, error: &Error) -> bool {
            match self.with {
                FailWith::Timeout => matches!(
                    error,
                    Error::Timeout { timeout } if *timeout == Duration::from_millis(250)
                ),
                FailWith::Cancelled => matches!(error, Error::Cancelled),
                FailWith::RowLimit => matches!(error, Error::RowLimit { max_rows: 3 }),
                FailWith::PermissionDenied => matches!(
                    error,
                    Error::PermissionDenied { message, .. } if message == DENIED
                ),
                FailWith::TypeMismatch => {
                    matches!(error, Error::TypeMismatch { message, .. } if message == UNSUPPORTED)
                }
                FailWith::Query => {
                    matches!(error, Error::Query { message, .. } if message == OUT_OF_MEMORY)
                }
                FailWith::Conversion => matches!(error, Error::Conversion { .. }),
            }
        }
    }

    /// The message of [`FailWith::PermissionDenied`].
    pub(super) const DENIED: &str = "permission denied for table users (SQLSTATE 42501)";

    /// The message of [`FailWith::TypeMismatch`].
    pub(super) const UNSUPPORTED: &str =
        "could not identify an equality operator for type json (SQLSTATE 42883)";

    /// The message of [`FailWith::Query`].
    pub(super) const OUT_OF_MEMORY: &str =
        "Out of Memory Error: could not allocate block of size 256.0 KiB (3.0 MiB/3.0 MiB used)";

    pub(super) struct StubConnection {
        tables: Vec<TableMetadata>,
        dialect: SqlDialect,
        answers: HashMap<String, RecordBatch>,
        failing: Vec<(String, Failure)>,
        executed: Vec<String>,
        options_seen: Vec<QueryOptions>,
    }

    impl StubConnection {
        /// A connection whose source has `tables` in the schema `main` and
        /// answers no statement yet.
        pub(super) fn new(tables: Vec<TableMetadata>) -> Self {
            Self {
                tables,
                dialect: SqlDialect::Generic,
                answers: HashMap::new(),
                failing: Vec::new(),
                executed: Vec::new(),
                options_seen: Vec::new(),
            }
        }

        /// This connection with `tables` as the discovered tables.
        pub(super) fn with_tables(mut self, tables: Vec<TableMetadata>) -> Self {
            self.tables = tables;
            self
        }

        /// This connection reporting `dialect`, [`SqlDialect::Generic`] by
        /// default.
        pub(super) fn with_dialect(mut self, dialect: SqlDialect) -> Self {
            self.dialect = dialect;
            self
        }

        /// This connection answering `sql` with `batch`, replacing an earlier
        /// answer.
        pub(super) fn answer(mut self, sql: String, batch: RecordBatch) -> Self {
            self.answers.insert(sql, batch);
            self
        }

        /// This connection failing `sql` with `failure`, as well as every
        /// statement it already fails.
        pub(super) fn failing(mut self, sql: &str, failure: Failure) -> Self {
            self.failing.push((sql.to_string(), failure));
            self
        }

        /// Every statement executed so far, in order.
        pub(super) fn executed(&self) -> Vec<String> {
            self.executed.clone()
        }

        /// The options of every statement executed so far, in order.
        pub(super) fn options_seen(&self) -> &[QueryOptions] {
            &self.options_seen
        }
    }

    /// A stream that yields its batch and then an error.
    struct FailingStream {
        schema: SchemaRef,
        batch: Option<RecordBatch>,
        error: Option<Error>,
    }

    impl Iterator for FailingStream {
        type Item = Result<RecordBatch>;

        fn next(&mut self) -> Option<Self::Item> {
            match self.batch.take() {
                Some(batch) => Some(Ok(batch)),
                None => self.error.take().map(Err),
            }
        }
    }

    impl RecordBatchStream for FailingStream {
        fn schema(&self) -> SchemaRef {
            self.schema.clone()
        }
    }

    impl Connection for StubConnection {
        fn capabilities(&self) -> Capabilities {
            Capabilities::supporting(&[
                Capability::MetadataDiscovery,
                Capability::QueryExecution,
                Capability::ResultStreaming,
            ])
        }

        fn discover(&self) -> Result<SourceMetadata> {
            let source = SourceId::new("files");
            Ok(SourceMetadata {
                source: source.clone(),
                schemas: vec![SchemaMetadata {
                    id: SchemaId::new(source, "main"),
                    tables: self.tables.clone(),
                }],
            })
        }

        fn execute(
            &mut self,
            sql: &str,
            options: &QueryOptions,
        ) -> Result<Box<dyn RecordBatchStream + '_>> {
            self.executed.push(sql.to_string());
            self.options_seen.push(*options);
            let failure = self
                .failing
                .iter()
                .find(|(failing, _)| failing == sql)
                .map(|(_, failure)| *failure);
            if let Some(
                failure @ Failure {
                    at: FailAt::Execute,
                    ..
                },
            ) = failure
            {
                return Err(failure.error());
            }
            let Some(batch) = self.answers.get(sql).cloned() else {
                return Err(Error::Query {
                    message: format!("unexpected statement: {sql}"),
                    source: None,
                });
            };
            match failure {
                Some(failure) => Ok(Box::new(FailingStream {
                    schema: batch.schema(),
                    batch: Some(batch),
                    error: Some(failure.error()),
                })),
                None => Ok(Box::new(MemoryStream::new(
                    batch.schema(),
                    vec![batch],
                    options,
                )?)),
            }
        }

        fn cancel_handle(&self) -> Result<CancelHandle> {
            Ok(CancelHandle::new(|| {}))
        }

        fn dialect(&self) -> SqlDialect {
            self.dialect
        }
    }

    /// The metadata of the table `name` in `files`.`main` with the given columns
    /// and declared types.
    pub(super) fn metadata(name: &str, columns: &[(&str, &str)]) -> TableMetadata {
        TableMetadata {
            id: SchemaId::new(SourceId::new("files"), "main").table(name),
            columns: columns
                .iter()
                .enumerate()
                .map(|(ordinal, (name, declared_type))| ColumnMetadata {
                    name: (*name).to_string(),
                    declared_type: Some((*declared_type).to_string()),
                    nullable: true,
                    ordinal,
                })
                .collect(),
            constraints: Vec::new(),
        }
    }

    /// A batch of the named columns.
    pub(super) fn batch(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
        RecordBatch::try_from_iter(columns).unwrap()
    }

    /// A batch with no rows and the given schema.
    pub(super) fn empty(schema: SchemaRef) -> RecordBatch {
        RecordBatch::new_empty(schema)
    }

    pub(super) fn int64(values: &[i64]) -> ArrayRef {
        Arc::new(Int64Array::from(values.to_vec()))
    }

    pub(super) fn utf8(values: &[&str]) -> ArrayRef {
        Arc::new(StringArray::from(values.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::{ArrayRef, Float64Array};
    use arrow_schema::{DataType, Field, Schema};

    use super::stub::{
        DENIED, FailAt, FailWith, Failure, StubConnection, batch, empty, int64, metadata, utf8,
    };
    use super::*;
    use crate::connector::SqlDialect;
    use crate::error::Error;
    use crate::metadata::TableMetadata;
    use crate::stream::QueryOptions;

    const GENERIC: SqlDialect = SqlDialect::Generic;

    /// A column of a stub table: its name, declared type, Arrow type, distinct
    /// count and top values.
    struct Column {
        name: &'static str,
        declared: &'static str,
        data_type: DataType,
        distinct: i64,
        top: &'static [(&'static str, i64)],
    }

    fn numeric(name: &'static str, distinct: i64) -> Column {
        Column {
            name,
            declared: "BIGINT",
            data_type: DataType::Int64,
            distinct,
            top: &[],
        }
    }

    fn text(name: &'static str, distinct: i64, top: &'static [(&'static str, i64)]) -> Column {
        Column {
            name,
            declared: "VARCHAR",
            data_type: DataType::Utf8,
            distinct,
            top,
        }
    }

    /// The metadata of `name` and `connection` answering every profiling
    /// statement of it, with `rows` rows and no NULL.
    fn profiled(
        connection: StubConnection,
        name: &str,
        rows: i64,
        columns: &[Column],
    ) -> (TableMetadata, StubConnection) {
        let declared: Vec<(&str, &str)> = columns.iter().map(|c| (c.name, c.declared)).collect();
        let table = metadata(name, &declared);
        let id = &table.id;
        let schema = Arc::new(Schema::new(
            columns
                .iter()
                .map(|c| Field::new(c.name, c.data_type.clone(), true))
                .collect::<Vec<_>>(),
        ));
        let mut connection = connection
            .answer(
                sql::bounded_row_count(GENERIC, id, DEFAULT_ROW_BUDGET + 1),
                batch(vec![("row_count", int64(&[rows]))]),
            )
            .answer(sql::columns(GENERIC, id, &table.columns), empty(schema));
        for column in columns {
            connection = connection.answer(
                sql::null_and_distinct_counts(GENERIC, id, column.name),
                batch(vec![
                    ("null_count", int64(&[0])),
                    ("distinct_count", int64(&[column.distinct])),
                ]),
            );
            connection = if column.data_type == DataType::Int64 {
                connection.answer(
                    sql::numeric_stats(GENERIC, id, column.name, false),
                    batch(vec![
                        ("min_value", int64(&[1])),
                        ("max_value", int64(&[column.distinct])),
                        (
                            "avg_value",
                            Arc::new(Float64Array::from(vec![1.5])) as ArrayRef,
                        ),
                    ]),
                )
            } else {
                let values: Vec<&str> = column.top.iter().map(|(value, _)| *value).collect();
                let counts: Vec<i64> = column.top.iter().map(|(_, count)| *count).collect();
                connection.answer(
                    sql::top_values(GENERIC, id, column.name),
                    batch(vec![
                        ("value", utf8(&values)),
                        ("value_count", int64(&counts)),
                    ]),
                )
            };
        }
        (table, connection)
    }

    /// `accounts.tier` references the natural key `plans.tier`; neither column
    /// is named like an id, so each is a measure once it is no longer a key.
    fn plans_and_accounts() -> (Vec<TableMetadata>, StubConnection) {
        let (plans, connection) = profiled(
            StubConnection::new(Vec::new()),
            "plans",
            3,
            &[numeric("tier", 3)],
        );
        let (accounts, connection) = profiled(
            connection,
            "accounts",
            6,
            &[
                numeric("id", 6),
                numeric("tier", 2),
                text("region", 2, &[("east", 4), ("west", 2)]),
            ],
        );
        let connection = connection.answer(
            sql::overlap(GENERIC, &accounts.id, "tier", &plans.id, "tier"),
            batch(vec![
                ("distinct_fk", int64(&[2])),
                ("matched_fk", int64(&[2])),
            ]),
        );
        (vec![plans, accounts], connection)
    }

    const TIER_KEY: &str = "accounts.tier->plans.tier";

    fn entity<'a>(prepared: &'a Prepared, table: &str) -> &'a SemanticEntity {
        prepared
            .model
            .entities
            .iter()
            .find(|entity| entity.table == table)
            .unwrap()
    }

    fn measure_names(entity: &SemanticEntity) -> Vec<&str> {
        entity.measures.iter().map(|m| m.name.as_str()).collect()
    }

    fn dimension_names(entity: &SemanticEntity) -> Vec<&str> {
        entity.dimensions.iter().map(|d| d.name.as_str()).collect()
    }

    /// A glossary entry for the `accounts.tier` column.
    fn service_level() -> Vec<GlossaryEntry> {
        parse_glossary(
            r#"[{"term": "service level", "definition": "The plan tier.",
                "synonyms": ["service level"], "mapsTo": {"table": "accounts", "column": "tier"},
                "confidence": 0.9}]"#,
        )
    }

    /// The verdicts document that rejects the tier relationship and adds
    /// `overrides`, unresolved.
    fn parsed_rejecting_tier(overrides: &str) -> ParsedVerdicts {
        parse_verdicts(&format!(
            r#"{{"verdicts": {{"{TIER_KEY}": "rejected"}}, "overrides": [{overrides}]}}"#
        ))
        .unwrap()
    }

    /// The observation time every test passes to [`prepare`].
    fn observed_at() -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_765_843_200_000)
    }

    /// The table ids of `tables`, in order.
    fn ids(tables: &[TableMetadata]) -> Vec<crate::TableId> {
        tables.iter().map(|table| table.id.clone()).collect()
    }

    /// [`parsed_rejecting_tier`] resolved against `tables`.
    fn rejecting_tier(tables: &[TableMetadata], overrides: &str) -> VerdictsDocument {
        parsed_rejecting_tier(overrides)
            .resolve(&ids(tables), observed_at())
            .unwrap()
    }

    #[test]
    fn prepare_without_curation_builds_the_model_from_the_inferred_relationships() {
        let (tables, mut connection) = plans_and_accounts();
        let options = QueryOptions::default();
        let prepared = prepare(
            &mut connection,
            &tables,
            &options,
            &ProfileOptions::default(),
            &Curation::default(),
            observed_at(),
        )
        .unwrap();

        let keys: Vec<String> = prepared
            .relationships
            .iter()
            .map(Relationship::key)
            .collect();
        assert_eq!(keys, [TIER_KEY]);
        assert_eq!(prepared.summary, CurationSummary::default());
        assert!(prepared.applied.is_empty());
        let names: Vec<&str> = prepared.profiles.iter().map(|p| p.table.name()).collect();
        assert_eq!(names, ["plans", "accounts"]);

        let plan = entity(&prepared, "plans");
        let account = entity(&prepared, "accounts");
        assert_eq!(account.belongs_to, ["Plan"]);
        assert_eq!(plan.has_many, ["Account"]);
        // Both endpoints are keys, so neither is a measure.
        assert_eq!(measure_names(plan), ["plans_count"]);
        assert_eq!(measure_names(account), ["accounts_count"]);
        assert_eq!(dimension_names(account), ["region"]);
        assert!(
            connection
                .options_seen()
                .iter()
                .all(|seen| *seen == options)
        );
    }

    /// AC-7: a rejected relationship leaves the model before it is built, so its
    /// association is gone and its endpoint columns are no longer keys.
    #[test]
    fn a_rejected_relationship_is_removed_before_the_model_is_built() {
        let (tables, mut connection) = plans_and_accounts();
        let curation = Curation {
            verdicts: Some(rejecting_tier(&tables, "")),
            glossary: Vec::new(),
        };
        let prepared = prepare(
            &mut connection,
            &tables,
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &curation,
            observed_at(),
        )
        .unwrap();

        assert!(prepared.relationships.is_empty());
        assert_eq!(
            prepared.summary,
            CurationSummary {
                rejected: 1,
                overridden: 0,
                added: 0
            }
        );
        let plan = entity(&prepared, "plans");
        let account = entity(&prepared, "accounts");
        assert!(account.belongs_to.is_empty());
        assert!(plan.has_many.is_empty() && plan.has_one.is_empty());
        // The former endpoints are measures again, qualified because both
        // tables now have a `sum_tier`.
        assert_eq!(measure_names(plan), ["plans_count", "plans_sum_tier"]);
        assert_eq!(
            measure_names(account),
            ["accounts_count", "accounts_sum_tier"]
        );
    }

    /// AC-7: an override adds its association, and its endpoints are keys.
    #[test]
    fn an_override_adds_its_association() {
        let (tables, mut connection) = plans_and_accounts();
        let curation = Curation {
            verdicts: Some(rejecting_tier(
                &tables,
                r#"{"from": {"table": "accounts", "column": "region"},
                    "to": {"table": "plans", "column": "tier"},
                    "confidence": 80, "cardinality": "many-to-one",
                    "signals": {"valueOverlap": 1, "nameSimilarity": 0, "typeMatch": 0.4, "cardinalityShape": 1}}"#,
            )),
            glossary: Vec::new(),
        };
        let prepared = prepare(
            &mut connection,
            &tables,
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &curation,
            observed_at(),
        )
        .unwrap();

        let keys: Vec<String> = prepared
            .relationships
            .iter()
            .map(Relationship::key)
            .collect();
        assert_eq!(keys, ["accounts.region->plans.tier"]);
        assert_eq!(prepared.relationships[0].from.table, tables[1].id);
        assert_eq!(
            prepared.summary,
            CurationSummary {
                rejected: 1,
                overridden: 0,
                added: 1
            }
        );
        let plan = entity(&prepared, "plans");
        let account = entity(&prepared, "accounts");
        assert_eq!(account.belongs_to, ["Plan"]);
        assert_eq!(plan.has_many, ["Account"]);
        assert_eq!(measure_names(plan), ["plans_count"]);
        assert_eq!(measure_names(account), ["accounts_count", "sum_tier"]);
        assert!(dimension_names(account).is_empty());
    }

    /// The glossary is merged after the model is built: an entry on a column
    /// that is a key has no target and is dropped, and the same entry applies
    /// once a verdict turns the column into a measure.
    #[test]
    fn the_glossary_is_merged_after_the_verdicts_shape_the_model() {
        let (tables, mut connection) = plans_and_accounts();
        let curation = Curation {
            verdicts: None,
            glossary: service_level(),
        };
        let prepared = prepare(
            &mut connection,
            &tables,
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &curation,
            observed_at(),
        )
        .unwrap();
        assert!(prepared.applied.is_empty());
        assert!(
            entity(&prepared, "accounts")
                .measures
                .iter()
                .all(|m| m.synonyms.is_none())
        );

        let (tables, mut connection) = plans_and_accounts();
        let curation = Curation {
            verdicts: Some(rejecting_tier(&tables, "")),
            glossary: service_level(),
        };
        let prepared = prepare(
            &mut connection,
            &tables,
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &curation,
            observed_at(),
        )
        .unwrap();
        let tier = entity(&prepared, "accounts")
            .measures
            .iter()
            .find(|m| m.column.as_deref() == Some("tier"))
            .unwrap();
        assert_eq!(tier.name, "accounts_sum_tier");
        assert_eq!(tier.description.as_deref(), Some("The plan tier."));
        assert_eq!(tier.synonyms, Some(vec!["service level".to_string()]));
        let targets: Vec<&str> = prepared.applied.iter().map(|c| c.target.as_str()).collect();
        assert_eq!(targets, ["accounts.tier", "accounts.tier"]);
    }

    /// Oracle: the ordering assertion of "prepareDataset applies glossary.json as
    /// curation, like verdicts.json": the glossary reaches the derived model's
    /// measure, and without it the measure has no synonym.
    #[test]
    fn prepare_applies_the_glossary_as_curation() {
        let sales = || {
            profiled(
                StubConnection::new(Vec::new()),
                "sales",
                4,
                &[
                    numeric("id", 4),
                    text("region", 2, &[("east", 2), ("west", 2)]),
                    numeric("amount", 4),
                ],
            )
        };
        let entries = parse_glossary(
            r#"[{"term": "revenue", "definition": "Money billed.", "synonyms": ["net revenue"],
                "mapsTo": {"table": "sales", "column": "amount"}, "confidence": 0.9}]"#,
        );
        let amount = |prepared: &Prepared| {
            prepared.model.entities[0]
                .measures
                .iter()
                .find(|m| m.column.as_deref() == Some("amount"))
                .map(|m| m.synonyms.clone())
                .unwrap()
        };

        let (table, mut connection) = sales();
        let curation = Curation {
            verdicts: None,
            glossary: entries,
        };
        let prepared = prepare(
            &mut connection,
            [&table],
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &curation,
            observed_at(),
        )
        .unwrap();
        assert_eq!(amount(&prepared), Some(vec!["net revenue".to_string()]));

        let (table, mut connection) = sales();
        let bare = prepare(
            &mut connection,
            [&table],
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &Curation::default(),
            observed_at(),
        )
        .unwrap();
        assert_eq!(amount(&bare), None);
    }

    /// An override that names no table of the source is refused when it is
    /// resolved against the tables `prepare` would read, which a caller does
    /// before `prepare` sends any statement.
    #[test]
    fn an_override_on_an_unknown_table_fails_to_resolve_against_the_source() {
        let (tables, _) = plans_and_accounts();
        let error = parsed_rejecting_tier(
            r#"{"from": {"table": "orders", "column": "tier"},
                "to": {"table": "plans", "column": "tier"},
                "confidence": 80, "cardinality": "many-to-one",
                "signals": {"valueOverlap": 1, "nameSimilarity": 1, "typeMatch": 1, "cardinalityShape": 1}}"#,
        )
        .resolve(&ids(&tables), observed_at())
        .err()
        .unwrap();
        assert!(
            matches!(error, Error::Config { ref field, .. } if field == "$.overrides[0].from.table"),
            "{error:?}"
        );
    }

    /// A table the role may not read is an observation of the prepared source,
    /// and the readable tables are still profiled, related and modelled.
    #[test]
    fn prepare_reports_an_unreadable_table_as_an_observation() {
        let (tables, connection) = plans_and_accounts();
        let secrets = metadata("secrets", &[("token", "VARCHAR")]);
        let mut connection = connection.failing(
            &sql::bounded_row_count(GENERIC, &secrets.id, DEFAULT_ROW_BUDGET + 1),
            Failure::new(FailAt::Execute, FailWith::PermissionDenied),
        );
        let all = [&tables[0], &tables[1], &secrets];
        let prepared = prepare(
            &mut connection,
            all,
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &Curation::default(),
            observed_at(),
        )
        .unwrap();

        let names: Vec<&str> = prepared.profiles.iter().map(|p| p.table.name()).collect();
        assert_eq!(names, ["plans", "accounts"]);
        assert_eq!(
            prepared.observations,
            [Observation {
                table: secrets.id.clone(),
                column: None,
                kind: ObservationKind::PermissionDenied,
                reason: DENIED.to_string(),
            }]
        );
        let keys: Vec<String> = prepared
            .relationships
            .iter()
            .map(Relationship::key)
            .collect();
        assert_eq!(keys, [TIER_KEY]);
    }

    #[test]
    fn every_connector_error_of_prepare_is_returned_unchanged() {
        let (tables, mut connection) = plans_and_accounts();
        prepare(
            &mut connection,
            &tables,
            &QueryOptions::default(),
            &ProfileOptions::default(),
            &Curation::default(),
            observed_at(),
        )
        .unwrap();
        let statements = connection.executed();
        // Every profiling statement of both tables, then the one overlap.
        assert_eq!(statements.len(), 13);

        for statement in &statements {
            for failure in Failure::ALL {
                let (tables, connection) = plans_and_accounts();
                let mut connection = connection.failing(statement, failure);
                let error = prepare(
                    &mut connection,
                    &tables,
                    &QueryOptions::default(),
                    &ProfileOptions::default(),
                    &Curation::default(),
                    observed_at(),
                )
                .err()
                .unwrap();
                assert!(
                    failure.produced(&error),
                    "{failure:?} {statement}: {error:?}"
                );
            }
        }
    }
}
