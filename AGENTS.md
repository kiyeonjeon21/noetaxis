# Agent guide

## Product direction

This repository is **Noetaxis** (renamed from QueryPad on 2026-12-15): a Rust-powered, local-first, agent-native data workspace with persistent sessions that macOS, iOS and iPadOS clients reattach to.
The vision is `docs/master-prompt.md`; the plan and its status are `ROADMAP.md`.

There are two implementations side by side.
The TypeScript one under `src/`, still named QueryPad, is the full-featured product: discovery, the semantic model, curation, the agent, MCP and the evals.
The Rust workspace under `crates/` holds Phases 1 and 2: core types, an engine-agnostic execution router, one read-only SQLite connector, a contained DuckDB connector for local data files and DuckDB database files, a read-only PostgreSQL connector, and a `noetaxis` CLI with `schema` and `query` over SQLite databases, DuckDB database files, CSV, Parquet and JSON files and PostgreSQL databases, with `query --route` and five limit flags; see [Rust workspace](#rust-workspace).
Phase 3, merged into `main` in pull request #32, adds to it: the core holds an engine-agnostic intelligence engine that ports the oracle's column profiling, relationship discovery, semantic model, verdicts and glossary curation, term catalog and lexical term resolution, metric compiler and engine evaluation grading, and the CLI prints its results with `profile`, `discover`, `model`, `resolve` and `metric` and grades it with `eval engine`.
Profiling and discovery run natively on SQLite, DuckDB and PostgreSQL, each in its own SQL dialect, within a row budget that marks every statistic exact, sampled or estimated; they report what they cannot read as observations, and report the foreign keys a source declares apart from the relationships they infer.
`noetaxis discover --graph <FILE>` also records each run into a versioned Data Context Graph, a SQLite file of typed nodes and edges with an explicit status, and `noetaxis graph accept` and `graph reject` record a user's decision on one of its relationships ([ADR 0013](docs/decisions/0013-data-context-graph-model-and-storage.md), [ADR 0014](docs/decisions/0014-knowledge-status-and-revision-semantics.md)).
`noetaxis graph import-datactx` imports a `.datactx` folder that the oracle's `inspect` wrote into a graph file, with its verdicts as decisions and its glossary as generated terms, and `graph export` and `graph import` carry a graph out of its file and back as one portable, versioned JSON document ([ADR 0015](docs/decisions/0015-datactx-import-and-portable-graph-export.md), [docs/graph-export-format.md](docs/graph-export-format.md)).
The Rust engine evaluation passes 18/18 cases on `evals/dataset` and 25/25 on `evals/dataset-hard`, as recorded with its commit and date in [docs/migration/engine-eval.md](docs/migration/engine-eval.md).
A parity check compares the Rust CLI with the TypeScript oracle on the CSV fixtures and on the two evaluation datasets, `evals/dataset` and `evals/dataset-hard`, the semantic model included; see [Verification](#verification).
An end-to-end acceptance test runs the whole Phase 3 scenario on `evals/dataset-hard` with the built binary and the oracle's `inspect`, and a PostgreSQL test checks that no password reaches a graph file or its export; see [Verification](#verification).
The TypeScript implementation is the **reference implementation and migration oracle** for the Rust core:

- Do not change its observable behavior, its artifact formats or its eval inputs to make Rust parity easier.
  Parity is measured against it, so a moved oracle measures nothing.
  Fix real defects in it as before, and say so.
- Its runtime identifiers stay `querypad` until the Rust CLI replaces them: the `querypad` bin and npm package name, `QUERYPAD_AI_PROVIDER`, the MCP server name, the `# QueryPad semantic model` header and the `.datactx/` directory.
- The Rust workspace sits beside it and never calls it at run time; it is measured against it, not linked.
- `docs/history/querypad-roadmap.md` holds the measured history of the TypeScript implementation.
  Its numbers are previously reported, not current: re-run them before citing them as current.

## Rust workspace

The root `Cargo.toml` is a virtual manifest that declares four members, `crates/noetaxis-core`, `crates/noetaxis-cli`, `crates/noetaxis-daemon` and `crates/noetaxis-protocol`, and pins every dependency once in `[workspace.dependencies]`.
The CLI and the daemon each depend on the core and on the protocol crate, and neither the core nor the CLI depends on the daemon.
The protocol crate depends on no other member, so it holds no daemon internals and a client needs only it.
There are no placeholder crates; a crate is split out only when a criterion in [ADR 0002](docs/decisions/0002-initial-crate-boundaries.md) holds, and [ADR 0016](docs/decisions/0016-daemon-crate-boundary-and-process-model.md) records the criterion of the daemon crate and of the Phase 4 crates still to come.

### `crates/noetaxis-core`

The engine-independent library.
Its default build links no database engine.
It has four features, all off by default: one per connector, `sqlite`, `duckdb` and `postgres`, and `graph-store` for the persistence of the Data Context Graph.

- `ident` - source-qualified identifiers that keep the original spelling and case.
- `metadata` - sources, schemas, tables, columns and constraints as declared.
- `error` - the structured `Error` enum every fallible function returns, with dedicated `ReadOnly`, `Cancelled`, `Conversion`, `Routing`, `RowLimit`, `Timeout`, `PermissionDenied` and `TypeMismatch` variants beside the generic `Query`.
  `RowLimit { max_rows }` reads `row limit of N reached: the result was cut off`, and `Timeout { timeout }` reads `statement timeout of MS ms exceeded`.
  `PermissionDenied { message }` is a query refused for a missing privilege, such as `SELECT` on a table; the PostgreSQL connector returns it for SQLSTATE 42501 and no other connector does.
  It reads `query failed: <message>`, exactly as `Query` does, so a printed error is the same text, and profiling matches it to report the table as an observation.
  `TypeMismatch { message }` is a query refused because an operation does not apply to a value's type, such as `COUNT(DISTINCT ...)` on `json`; the PostgreSQL connector returns it for SQLSTATE 42883, 42804 and 42846 and no other connector does.
  It also reads `query failed: <message>`, and profiling matches it to leave the column out with an observation; a failure for want of a resource, such as DuckDB's memory limit or PostgreSQL's SQLSTATE classes 53 and 54, is `Query` and ends the run.
- `config` - source configuration, with a credential held in a redacting `Secret`, and the `SourceKind` of a source: `sqlite`, `file` (CSV, Parquet or JSON), `duckdb` (a DuckDB database file) or `postgres`.
- `capability` - the explicit `Capabilities` report of a connector.
- `stream` - the `RecordBatchStream` result interface and the `QueryOptions` limits every connector honors: `max_batch_rows`, the bound on rows per batch (8192 by default); `max_rows`, an optional bound on the rows of the whole result; and `statement_timeout`, an optional bound on how long a statement may run (below 1 ms it counts as 1 ms).
  `QueryOptions::default()` and `QueryOptions::with_max_batch_rows` set neither `max_rows` nor `statement_timeout`; the chainable setters `max_rows` and `statement_timeout` add them.
  A result cut off by `max_rows` yields exactly `max_rows` rows and then a final `Err(Error::RowLimit)`, never a clean end after dropped rows; a result with exactly `max_rows` rows, or fewer, ends cleanly.
  DuckDB applies it by wrapping its stream in the public adaptor `RowLimitStream`.
  SQLite and PostgreSQL convert each value, so they apply it in their own streams and never convert a row past the limit: no batch or fetch holds more rows than the limit leaves, and after the last allowed row one more step or one-row fetch only checks whether a row follows.
  A value past the limit that cannot be converted therefore never fails a query whose allowed rows convert.
  A statement that runs past its timeout fails with `Error::Timeout`, which is distinct from `Error::Cancelled`: `Cancelled` comes only from a `CancelHandle`.
  SQLite and DuckDB time a statement with the private `watchdog` module (compiled only with either feature), a timer thread that records that it fired before it interrupts the connection and is joined when the stream ends, fails or is dropped, so it never interrupts a later query.
- `connector` - the `Connector` and `Connection` traits and the `CancelHandle`; `Connector::from_configs` opens several sources in one session, and its default accepts exactly one.
  `Connection::dialect` reports the `SqlDialect` a connection speaks, `Generic`, `Sqlite`, `DuckDb` or `Postgres`, so code that writes SQL for any connection writes statements the engine accepts; its default is `Generic`, and the SQLite, DuckDB and PostgreSQL connections override it.
  The enum names no engine crate and compiles with no feature.
- `route` - the execution router: `route` takes the sources a query names and returns a `RouteDecision` (engine, sources, reason, printed as three `engine:`, `source:` or `sources:`, and `reason:` lines) or refuses the target with `Error::Routing`, such as a PostgreSQL URL with a local file, which is cross-source execution and out of scope until Phase 8.
  It reads only source names and kinds and compiles with no feature; its module documentation is the rules table, and [ADR 0008](docs/decisions/0008-execution-routing.md) records the decision.
- `intelligence` (`src/intelligence.rs`, `src/intelligence/`) - the intelligence engine, a port of the oracle's column profiling (`src/engine/duckdb/profile.ts`) and relationship discovery (`src/core/discovery/signals.ts` and `relationships.ts`) with the same signals, weights, floors, pruning, best-target selection, one-to-one dedupe and `relationshipKey` format.
  It compiles with no feature and is written against `Connection`, `QueryOptions`, the metadata types, `Error` and Arrow only: it reads tables and columns with `Connection::discover` and sends every statement, each a single SELECT that its `sql` submodule builds in the `SqlDialect` that `Connection::dialect` reports, through `Connection::execute` with the caller's `QueryOptions`.
  The DuckDB and generic dialects send the oracle's statements, byte for byte the same; PostgreSQL casts `AVG` to `DOUBLE PRECISION`, reads `MIN` and `MAX` of a decimal as text and orders top values with `COLLATE "C"`; SQLite reads its column types from one row holding the first non-null value of every column and writes a BLOB value with `hex()`.
  `profile_tables` returns a `ProfileReport` of profiles and observations: each table's row count and, per column, its declared type, kind, null count, null percent, distinct count, `min`, `max`, `avg` and top values.
  `ProfileOptions::row_budget`, `DEFAULT_ROW_BUDGET` (1,000,000) rows by default, is the most rows it reads from one table: a bounded count of at most the budget plus one row decides, a table within the budget is read whole and every statistic is `Exact`, and a larger table is read through a sample of at most the budget's rows (PostgreSQL `TABLESAMPLE BERNOULLI ... REPEATABLE(1)` when the server has a row estimate, DuckDB `USING SAMPLE reservoir(... ROWS) REPEATABLE (1)`, otherwise `LIMIT`), its row count `Estimated`, its column statistics `Sampled` and unscaled, with the sample size recorded.
  `discover_relationships` takes the tables' metadata and their profiles and returns a `Discovery` of relationships and observations: a declared foreign key of one column between two profiled tables is a relationship of kind `Declared`, provenance `Constraint` with its constraint name, confidence `DECLARED_CONFIDENCE` (100) and its signals as evidence only, never filtered or scored; inference finds the edges of kind `Inferred` and provenance `Inference`, with an integer confidence, a cardinality and the four signals `valueOverlap`, `nameSimilarity`, `typeMatch` and `cardinalityShape`, and drops an inferred edge between the two columns of a declared key; every relationship carries the `observed_at` time its caller gives.
  Discovery over tables or profiles of more than one source is refused with `Error::Routing` before any statement, with a message that starts with `CROSS_SOURCE_REFUSAL`, "cross-source discovery is out of scope until Phase 8".
  A column's kind (`numeric`, `date`, `boolean`, `text` or `other`) is a function of its Arrow `DataType`, read from the result schema of the columns statement, never of the declared type text; `ColumnKind::from_data_type` in `src/intelligence/kind.rs` is the mapping.
  What it cannot read or report is an `Observation`, never a failed run and never a zero: `Error::PermissionDenied` of any statement of a table (`permission-denied`, the table has no profile), `Error::TypeMismatch` or `Error::Conversion` of one column's statement (`column-skipped`, the column is left out; `Error::Query`, which may report a resource limit such as DuckDB's memory limit, ends the run), and in discovery a composite foreign key (`composite-foreign-key`), a declared key with an endpoint that has no profile (`foreign-key-unprofiled`) and a table whose bare name an earlier profiled table has (`ambiguous-table-name`).
  Every other error of `discover`, `execute` or a result batch is returned unchanged, so `Error::Timeout`, `Error::RowLimit` and `Error::Cancelled` end the run and no statistic or overlap is ever zeroed because a statement failed, unlike in the oracle.
  Its module documentation is the specification of the statements, the dialects, the row budget and exactness, declared and inferred relationships, the kind mapping, the arithmetic, the errors and the observations, and its unit tests run on a stub `Connection` with no engine; [ADR 0010](docs/decisions/0010-intelligence-engine-boundary.md) records the boundary and [ADR 0012](docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md) the dialect layer, the budget, the observations and declared relationships.
  Its pure submodules, which send no statement, port the rest of the oracle's deterministic intelligence:
  - `semantic` - `build_semantic_model`, a port of `src/core/discovery/semantic-model.ts` without YAML rendering and without `generatedAt`: one entity per table with its synonyms, its dimensions (name, column, kind `categorical` or `time`, grain, values), its measures (name, agg `count` or `sum`, column, grain) and its `belongsTo`, `hasMany` and `hasOne` associations.
  - `verdicts` - `parse_verdicts` and `apply_verdicts`, a port of `verdicts.ts`: rejected relationships are dropped and overrides upserted by `relationshipKey`, whatever their kind; an override is a relationship of kind `Inferred` with the provenance `Override`.
  - `glossary` - `parse_glossary`, `parse_glossary_document` and `merge_glossary`, a port of `glossary.ts`: entries of confidence 0.5 or more add descriptions and synonyms to the entity, dimension or measure they map to, and entries that name no table or column of the model are dropped.
  - `terms` - `build_term_catalog`, `format_target`, `lexical_score` and `resolve_terms`, a port of `term-catalog.ts` and `term-search.ts`: the lexical score and its Reciprocal Rank Fusion ranking, fused with the cosine of vectors only when the caller supplies them; nothing computes an embedding.
  - `metric` - `compile_metric`, a port of `compile-metric.ts`: a measure with dimensions and filters compiled to one SQL query over one fact table and one-hop many-to-one joins, or refused with the oracle's reason for a fan-out, an ambiguous join, a table not joinable in one hop, an unknown metric, dimension or filter column and an unsupported operator.
    The oracle's final `isReadOnlyQuery` check of the SQL it built is not ported.
    That check splits the text on every `;`, so the oracle refuses a metric whose quoted identifier or string literal holds a `;`, such as a filter on `'a; drop'`, and Rust compiles it.
    Rust keeps compiling it because every identifier is quoted and every literal escaped, so the SQL is one SELECT, and the connector that runs it refuses any statement that is not read-only.
  - `eval` - `parse_cases`, `grade` and `summary_line`, a port of the grading of `src/evals/run-engine.ts`, the `EngineCase` shape of `src/evals/types.ts` and the summary line of `src/evals/report.ts` for the four case kinds `relationship`, `entity`, `metric` and `term`; any other kind fails, and a case of a known kind without the field its grading needs is an `error` for that case only.

  The function `prepare`, in `src/intelligence.rs`, runs the oracle's order of `prepareDataset` on one connection: profile the tables within the row budget, discover their relationships, apply the verdicts, build the model, merge the glossary; it keeps the observations of profiling and discovery in `Prepared::observations`.
  Verdicts act before the model is built and the glossary after it, and `prepare` takes overrides already resolved to tables.
  `ParsedVerdicts::resolve` resolves them by bare table name, and an override that names a table the connection does not have is an `Error::Config` there, so a caller resolves them before `prepare` profiles any table and can name the verdicts file in the error.
  The semantic layer names every table by its bare name, as `TableId::name` gives it and as the oracle's strings do, and the metric compiler writes tables in its SQL by their bare quoted name, such as `FROM "orders"`; profiling statements keep the schema-qualified form.
  The oracle tests of `test/semantic.test.ts`, `test/verdicts.test.ts`, `test/glossary.test.ts`, `test/term-search.test.ts` and `test/compile-metric.test.ts` are ported as unit tests beside the code they cover, each citing its oracle title; the ones not ported, each for an out-of-scope feature, are listed with their reasons under "Oracle tests not ported" in the module documentation of `src/intelligence.rs`.
  [ADR 0011](docs/decisions/0011-semantic-layer-and-engine-evaluation.md) records the decisions of this second part.
- `graph` (`src/graph.rs`, `src/graph/`) - the Data Context Graph: what discovery found in one source, as typed nodes and edges with an explicit status, recorded run after run as revisions, with the user's decisions on relationships kept apart from them.
  Its module documentation is the specification; [ADR 0013](docs/decisions/0013-data-context-graph-model-and-storage.md) records the model and the storage, [ADR 0014](docs/decisions/0014-knowledge-status-and-revision-semantics.md) the statuses, decisions, revisions and conflicts, and [ADR 0015](docs/decisions/0015-datactx-import-and-portable-graph-export.md) the `.datactx` import, the portable form and the amendments to ADR 0014 they need.
  - `model` - nine node kinds (`source`, `table`, `column`, `relationship`, `entity`, `dimension`, `measure`, `glossary-term`, `observation`), twelve directed edge kinds, and the five statuses `declared`, `observed`, `inferred`, `generated` and `approved`.
    A `NodeId` is the kind, a colon and the quoted `Display` of the `ident` types, such as `column:"shop.db"."main"."Orders"."customer_id"`, so it is source-qualified, keeps case and is the same on every run; a relationship's `relationshipKey` is its `key` property.
    `GRAPH_SCHEMA_VERSION` is the schema version of the graph file, 3.
    A `Decision` holds its verdict, who recorded it, when, and `facts: Option<DecisionFacts>`, the confidence, cardinality and signals the relationship had when decided, all three present or all three absent; schema version 3 makes them nullable in the decisions table, so that an import can decide on a relationship known only by its key.
  - `record` - `observe` runs one recording run through `Connection` in the order of `prepare`: profile, discover, `apply_verdicts` with the graph's decisions as verdicts and no override, `build_semantic_model`; it returns a `RunSnapshot` of every node and edge and the conflict candidates of the decided relationships, measuring the overlap of an accepted pair discovery no longer reports with `intelligence::measure_value_overlap`.
    `GraphView::semantic_model` rebuilds the model from the latest revision's entity, dimension and measure nodes.
  - `traverse` - `traverse` returns the `Subgraph` of some tables or terms: its tables, columns, relationships with status and confidence, entities and measures with their grain, each list in a documented total order; a decided relationship without facts has no confidence.
  - `datactx` - pure parsers of the five `.datactx` files the import reads, each from its JSON text (`parse_schema_file`, `parse_relationships_file`, `parse_semantic_model_file`, `parse_verdicts_file`, which reads with `intelligence::parse_verdicts` once the version check passed, and `parse_glossary_file`), `parse_files`, which names the file at fault, and `build_import`, which checks the references between files and returns one `DatactxImport` for a source: a `RunSnapshot` with the node identifiers, edge kinds and property shapes `record` writes (the source `declared`, tables and columns `observed`, relationships, entities, dimensions and measures `inferred`), the verdicts and the glossary entries.
    Every imported node and edge carries the property `importedFrom`, `{"file":..,"generatedAt":..}`, written by `imported_from`, and `keyed_relationship` builds the relationship node of a verdict key no relationship of the graph has, without facts.
    A refusal is `Error::Config` with the JSON path at fault: invalid JSON, a wrong shape, a top-level `version`, `schemaVersion` or `formatVersion` key (the format has none), an item of any file but verdicts.json with a `status`, `decision` or `verdict` key, and a reference to what another file does not hold.
  - `portable` - the portable form of a whole graph, `PortableGraph`: `to_json` writes it from structs in declaration order, so the same graph gives the same bytes, and `parse` and `check` refuse with `Error::Config` and the JSON path invalid JSON, a wrong shape, a `format` other than `PORTABLE_FORMAT`, a `formatVersion` other than `PORTABLE_FORMAT_VERSION` (1) or a `graphSchemaVersion` other than `GRAPH_SCHEMA_VERSION`, naming the one found and the one supported, and status `approved` on a node, an edge or an item outside the decision history; [docs/graph-export-format.md](docs/graph-export-format.md) specifies every field.
  - `store` (only with `graph-store`) - `GraphStore`, one SQLite file in WAL mode at a path the caller always gives, with no default location; a path with a `.datactx` component is refused before anything is created.
    The file's `PRAGMA user_version` is read before anything is written: a newer version is refused with the found and the supported version and the file unchanged, and an older one is migrated by the numbered steps of `MIGRATIONS` in one transaction; step 3 rebuilds the decisions table, keeping every row, its sequence, its index and its append-only triggers, with nullable facts.
    Each recording run appends one revision holding the full snapshot; a graph is bound to the `SourceId` of its first run, and a run over another source is refused.
    `decide` records an accepted or rejected decision by `relationshipKey` in an append-only table, and refuses a relationship without facts.
    Status `approved` is written only by the private `approve`, which is reached from `decide`, from `import_datactx` for the verdicts of an imported verdicts.json only, and from `import_portable` for the decision history of a portable document only; `record_run`, `record_discovery`, `ingest`, `record_glossary` and the snapshot and glossary terms of `import_datactx` refuse an item claiming `approved` or a decision with `Error::GraphInput` before anything is written.
    `import_datactx` writes one `DatactxImport` in one immediate transaction: the snapshot as a new revision observed at schema.json's `generatedAt`, each verdict as a decision recorded by `import:verdicts.json` at that time, and each glossary entry as a glossary term `generated`.
    `export_portable` reads the whole graph from one snapshot of the file, and `import_portable` refuses a graph that holds a source, a revision, a decision or an item, never merging, and writes the document in one transaction.
    A run never changes or removes a decided relationship; when it finds an endpoint of a decided relationship gone (`endpoint-missing`) or the overlap of an accepted one under 0.5 (`overlap-below-floor`), it records and returns the conflict, and the relationship stays approved and is marked stale until a run without the conflict.
    Every logical write is one transaction.
- `arrow` - the re-exported `arrow-array` and `arrow-schema` crates.
- `sqlite` (`src/sqlite.rs`, `src/sqlite/`) - the read-only SQLite connector: schema discovery, query execution as a lazily stepped Arrow batch stream, and cancellation through SQLite's interrupt.
  Its module documentation is the specification of the read-only layers, the SQLite-to-Arrow type rule, the mixed-storage-class rule and the limits.
  A row limit drops the SQLite stream, which finalizes the statement; a statement timeout arms the watchdog before the first batch is stepped and interrupts the connection through the same SQLite interrupt as cancellation, and the interrupted step fails with `Error::Timeout`.
  The timeout is wall-clock time from `execute` until the stream ends or is dropped, so the time the consumer spends between batches counts.
- `duckdb` (`src/duckdb.rs`, `src/duckdb/`) - the contained DuckDB connector for one or more CSV, Parquet or JSON files queried together, each exposed as one view named after its file stem, or for exactly one DuckDB database file opened read-only; it discovers tables and views with their DuckDB types from the engine catalog, streams query results as a lazily fetched Arrow batch stream, and cancels a running query through the `duckdb` crate's `interrupt_handle()`.
  Its module documentation is the specification of the view naming (a colliding or non-identifier stem is an error, never a renamed view), the session shapes, the containment settings and their order, the read-only check, which layer refuses which action, discovery, cancellation and the limits; [ADR 0007](docs/decisions/0007-embedded-duckdb.md) records the decision and the evidence.
  A row limit drops the DuckDB stream and with it the statement and its pending result, which stops the query even inside an engine chunk; a statement timeout arms the watchdog before the read-only check and interrupts the connection through the same `interrupt_handle()` as cancellation, an engine failure seen once it fired is `Error::Timeout`, and a cancellation through the `CancelHandle` still wins as `Error::Cancelled`.
  As on SQLite, the timeout is wall-clock time from `execute` until the stream ends or is dropped.
  The session's `memory_limit` and `threads` are set explicitly, never left to DuckDB's machine-dependent defaults (80% of the memory, one thread per core): `DuckDbLimits` holds `memory_limit_bytes` and `threads`, 4 GiB (`DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES`) and 4 (`DuckDbLimits::DEFAULT_THREADS`) by default, and `DuckDbConnector::with_limits` chooses others.
  They are applied with the open settings, so before `allowed_paths`, external access off and `lock_configuration`, and no SQL can change them afterwards.
  The session has no temporary directory, so DuckDB cannot spill to disk and a query that needs more than the memory limit fails with DuckDB's out-of-memory error, an `Error::Query`; hence the generous default.
- `postgres` (`src/postgres.rs`, `src/postgres/`) - the read-only PostgreSQL connector on `tokio-postgres`, driven on one dedicated thread per connection with its own runtime: a `postgres://` or `postgresql://` URL with the password moved into a `Secret` (or taken from `PGPASSWORD`), TLS through rustls with `sslmode` `disable`, `require` or `verify-full` (the default), schema discovery from `pg_catalog`, queries as a lazily fetched Arrow batch stream with every listed PostgreSQL type mapped to Arrow exactly or refused with `Error::Conversion` naming the column and a cast to text, every session in the time zone UTC, and cancellation through the server's cancel token.
  Its module documentation is the specification of the URL, the password sources, the `sslmode` rules, the two read-only layers and what a read-only transaction does not stop, the type mapping table with the field metadata key `noetaxis.postgres.type` (`POSTGRES_TYPE_METADATA_KEY`), the session time zone, discovery, cancellation and the limits; [ADR 0009](docs/decisions/0009-postgresql-connector.md) records the decision and the evidence.
  A row limit drops the PostgreSQL stream, so the worker fetches no further batch and rolls the query's transaction back.
  A statement timeout is the server's own: the worker sends `SET LOCAL statement_timeout = <ms>` inside the query's read-only transaction before the statement is prepared, so the setting ends with the rollback and never stays on the session.
  The server times each fetch of `max_batch_rows` rows through the portal on its own, so the timeout bounds the server's time for one batch, not the whole result, and the consumer's time between batches does not count.
  The server reports a timeout and a cancel request with the same SQLSTATE 57014; for a query with a timeout, its message tells them apart into `Error::Timeout` and `Error::Cancelled`, and a message in another language is `Error::Cancelled` only when this connection's `CancelHandle` was called while the query ran.
  Values are decoded by hand from the server's binary format in `src/postgres/decode.rs`, so no decoding crate or driver `with-*` feature is pinned.

Rules for the core:

- The `sqlite` and `graph-store` features are off by default and are the only things in the core that pull in `rusqlite` (with `bundled`, `hooks` for the authorizer that refuses setter pragmas, and `column_decltype` for the declared types that make a `DECIMAL` column `Float64`).
  The daemon also depends on `rusqlite` directly, for its workspace store, through the same workspace pin with no feature of its own, so one pinned line serves all three and the workspace links one SQLite.
  The core must build, lint and test with `--no-default-features`.
- In the library, no `rusqlite` type appears outside the `sqlite` module and the `graph::store` module, so SQLite stays behind the two feature boundaries ([ADR 0013](docs/decisions/0013-data-context-graph-model-and-storage.md), "The `graph-store` feature").
- The `duckdb` feature is off by default and is the only thing that pulls in the `duckdb` crate, pinned `~1.20001` with `default-features = false` and the `parquet` and `json` features, which compile DuckDB from source (`bundled`) with both formats linked in, so nothing is downloaded at build time or at run time.
- No `duckdb` crate type appears outside the `duckdb` module, so that engine stays behind its feature boundary too.
- The `postgres` feature is off by default and is the only thing that pulls in the PostgreSQL driver (`tokio-postgres`), the TLS crates (`tokio-postgres-rustls`, `rustls` with the `aws-lc-rs` provider, `webpki-roots`) and the `tokio` runtime.
  No driver, TLS or runtime type, and no mention of `tokio_postgres`, `tokio::` or `rustls`, appears in `src/` outside the `postgres` module.
- A PostgreSQL statement that is not a single read-only statement is refused with `Error::ReadOnly` by the client-side check before anything is sent, and every session runs with `default_transaction_read_only` on and every statement in a read-only transaction that is rolled back.
  Do not loosen either layer.
- A DuckDB session reads the data files or the one database file it was given and nothing else, and a statement that is not a single SELECT is refused with `Error::ReadOnly` before it is prepared.
  Do not loosen the containment settings or the read-only check.
- The DuckDB `memory_limit` and `threads` stay inside the locked configuration: they are set with the open settings, before `lock_configuration`, and a unit test in `src/duckdb.rs` checks that SQL cannot change them after the lock.
  Never set or relax either after the lock, and never unlock the configuration to do it.
- A limit hit is never silent: a cut-off result ends with `Err(Error::RowLimit)` and a statement past its timeout fails with `Error::Timeout`, never with `Error::Cancelled` or a clean end.
- The router stays engine-agnostic: it reads only the name and kind of each source, does no I/O, and its public items name no engine crate type and no item of the `sqlite` or `duckdb` modules.
  A caller maps its `Engine` to a connector, and a session over several sources is opened only through `Connector::from_configs`, never through an engine-specific constructor.
- The intelligence engine stays engine-agnostic: it uses only `Connection`, `QueryOptions`, the metadata types, `Error` and Arrow, names no `duckdb`, `rusqlite` or `tokio_postgres` item and no item of the `sqlite`, `duckdb` or `postgres` modules, and holds no `cfg(feature` attribute, so the build with `--no-default-features` would fail on such a reference.
  It decides which SQL to write only from the `SqlDialect` the connection reports, and a column's kind only from the Arrow `DataType`, never from engine type names.
  It never turns a failed statement into a zero, `null` or empty statistic: a failure it works around is an observation, and every other failure ends the run.
  Every statement it sends that names a table over the row budget is the bounded count, the row estimate or a statement that reads the table's sample, drawn with the dialect's sampling clause or a row bound, and every statistic of such a table is marked sampled.
  Its parsers of verdicts, glossary and case files are pure functions over the JSON text, on `serde` and `serde_json`, which are already pinned in `[workspace.dependencies]`; reading a file stays in the CLI.
  It holds no embedding, LLM or HTTP client dependency.
  A crate is split out of it only when an ADR 0002 criterion holds ([ADR 0010](docs/decisions/0010-intelligence-engine-boundary.md), "The crate boundary").
- Arrow comes only from `arrow-array` and `arrow-schema`, pinned once in the root manifest; do not add the `arrow` facade.
  Other crates reach Arrow through `noetaxis_core::arrow`, so the workspace has one Arrow major ([ADR 0003](docs/decisions/0003-arrow-data-plane-and-version-pin.md)).
- The SQLite connector always opens its database read-only, and a statement that is not a single read-only statement returning rows is refused with `Error::ReadOnly` before it is stepped.
  Do not loosen either layer.
- In the library, the graph store is the only code that opens a SQLite file for writing, and only its own graph file, through its own connection.
  It never reuses, shares or loosens the SQLite connector's read-only layers.
- The `graph` module, apart from `graph::store`, stays engine-free: it runs discovery only through `Connection` and the intelligence engine, and its one `cfg(feature` attribute is the one that compiles `store`.
- A graph file is never created or opened inside a `.datactx` folder, and it has no default location: every command names it with `--graph <FILE>`.
- Status `approved` is written only by the private `approve` function, reached from `GraphStore::decide`, from `GraphStore::import_datactx` for the verdicts of an imported verdicts.json and from `GraphStore::import_portable` for the decision history of a portable document ([ADR 0015](docs/decisions/0015-datactx-import-and-portable-graph-export.md), "The single approval path"); every other write path, and every other part of either import, refuses an item that claims it or carries a decision, before anything is written.
  A recording run never changes or removes a decision or a decided relationship; a contradiction is a recorded conflict and a stale marker, never an edit ([ADR 0014](docs/decisions/0014-knowledge-status-and-revision-semantics.md)).
- A change to the graph file's tables is a new numbered step appended to `graph::store::MIGRATIONS`, with `GRAPH_SCHEMA_VERSION` raised to its number; a released step is never edited.

### `crates/noetaxis-cli`

A binary crate that builds the executable `noetaxis` and enables the core's `sqlite`, `duckdb`, `postgres` and `graph-store` features; it has no features of its own.
It holds source detection, argument parsing, output rendering and process concerns, asks `noetaxis_core::route` which engine runs a command, and talks to the connectors only through the `Connector` and `Connection` traits once one is built.
For its `daemon` client group it also depends on `noetaxis-protocol` and on a client transport through the workspace pins: `tokio` (a current-thread runtime on the pinned `rt`, `net` and `time`), `hyper` (`client`, `http1`), `hyper-util` (`tokio`), `http-body-util`, `tokio-tungstenite` (`handshake`), `futures-util` (`sink`) and `getrandom`; it never depends on `noetaxis-daemon`.

- `noetaxis schema <PATH>` prints every table and view of one source with its columns and constraints.
- `noetaxis query <PATH>... <SQL>` runs one read-only statement on one SQLite database, one DuckDB database file, one or more CSV, Parquet or JSON files queried together under their file stems, or one PostgreSQL database, and prints a tab-separated header and rows, batch by batch.
  The cell format (bare `NULL`, quoted text, `x'..'` blobs, bare `true` or `false`, bare `YYYY-MM-DD` dates, and for PostgreSQL's types bare decimals with every digit of their scale, `HH:MM:SS[.ffffff]` times, ISO timestamps with a final `Z` for a `timestamptz`, ISO 8601 intervals and `[a, b]` lists) is documented in `src/query.rs`.
- `noetaxis profile <PATH>...` prints the profile of every table of its sources, and `noetaxis discover <PATH>...` the foreign keys those tables declare and the relationships inferred between them; both compute them with the core's `intelligence` engine; `profile` stores nothing, and `discover` stores nothing unless `--graph <FILE>` names a graph file to record the run into (see below).
  Each takes one or more paths, detected and routed exactly as for `query`, so a SQLite database, a DuckDB database file, one or more CSV, Parquet or JSON files or a PostgreSQL URL, and opens one session over all of them with `Connector::from_configs`; a data file is the table named by its file stem.
  Each writes one JSON document on stdout, followed by one newline, with the oracle's field names first and the keys of [ADR 0012](docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md) after them, in this order, as [ADR 0010](docs/decisions/0010-intelligence-engine-boundary.md) and ADR 0012 fix and `src/intelligence.rs` writes it:

  ```text
  profile:  {"tables":[{"tableName":..,"rowCount":..,"columnCount":..,"columns":[{"name":..,"type":..,"kind":..,"nullCount":..,"nullPercent":..,"distinctCount":..,"min":..,"max":..,"avg":..,"topValues":[{"value":..,"count":..}],"exactness":{"nullCount":..,"distinctCount":..,"min":..,"max":..,"avg":..,"topValues":..}}],"rowCountExactness":..,"sampleSize":..}],"observations":[{"schema":..,"table":..,"column":..,"kind":..,"reason":..}]}
  discover: {"relationships":[{"key":..,"from":{"table":..,"column":..},"to":{"table":..,"column":..},"confidence":..,"cardinality":..,"signals":{"valueOverlap":..,"nameSimilarity":..,"typeMatch":..,"cardinalityShape":..},"kind":..,"provenance":{"source":..,"constraint":..},"observedAt":..}],"observations":[{"schema":..,"table":..,"column":..,"kind":..,"reason":..}]}
  ```

  Table names are bare, without their schema; tables of data files are in argument order; `key` is `from_table.from_column->to_table.to_column`; relationships of both kinds are ordered by confidence descending, then by key ascending.
  Each takes `--row-budget <ROWS>`, the most rows profiling reads from one table, a whole number of at least 1, 1000000 by default.
  A table within it is read whole: `rowCountExactness` and every marker of a column's `exactness` are `exact`, and `sampleSize` is `null`.
  A larger table is profiled on a sample of at most that many rows, which `discover` also reads: `rowCountExactness` is `estimated` (`rowCount` is the PostgreSQL server's estimate, or else the budget plus one, a lower bound), every marker is `sampled`, and `sampleSize` is the number of rows of the sample, which the statistics and `nullPercent` describe unscaled.
  A relationship's `kind` is `declared`, with confidence 100, `provenance` `{"source":"constraint","constraint":<name or null>}` and its signals as evidence only, or `inferred`, with `{"source":"inference","constraint":null}`; no column pair is reported under both kinds.
  `observedAt` is the time of the run in Unix milliseconds, taken once, so every relationship of a run has the same value.
  An observation is what could not be read or reported, instead of a failed run: `permission-denied` for a table the role may not read, which then has no profile, and `column-skipped` for a column left out of `columns` but still counted in `columnCount`, and in `discover` also `composite-foreign-key`, `foreign-key-unprofiled` and `ambiguous-table-name`; `column` is `null` for an observation about a whole table, `reason` is the engine's message, and an observation never changes the exit status.
  The same sources in the same order print the same bytes, apart from `observedAt`, and the oracle's `generatedAt` timestamp is not printed.
  A PostgreSQL URL together with a local file is refused by the router before any source is opened, with one `error:` line naming cross-source execution and Phase 8 and exit status 1.
  Each takes the five limit flags of `query` below, parsed and refused the same way, and they apply to each statement on its own.
  The document is written only once every statement has finished, so a failed run prints nothing on stdout and one `error:` line on stderr, and exits with the statuses of `query`: 0 on success or an output closed early, 1 on an error, 2 on a usage error, an invalid `--row-budget` included, 3 when a statement returned more rows than `--max-rows` allows and 4 when a statement ran past `--statement-timeout-ms`, with `error: statement timeout of MS ms exceeded`.
  Their long help lists the output form, the budget, the observation kinds and these statuses.
- `noetaxis discover <PATH>... --graph <FILE>` also records the run into the graph file `FILE` as one new revision ([ADR 0013](docs/decisions/0013-data-context-graph-model-and-storage.md)).
  The file is created when it does not exist, and is opened and checked before any source is opened: a path inside a `.datactx` folder, a missing parent directory, a file of a newer schema version and a database that is not a graph file are each one `error:` line with exit status 1, and nothing is created.
  stdout holds the same document as without `--graph`, apart from `observedAt`, and the run is recorded with the same tables, limits, row budget and observation time; the CLI profiles and discovers a second time in the same session to record it.
  A graph file holds the source of its first recording, and a run over another source, such as the same files under another path, is refused with status 1.
  For each conflict the run records, a decided relationship whose endpoint table or column is gone or an accepted one whose value overlap fell under 0.5, one line `conflict: <key>: <reason>` is written to stderr, with reason `endpoint-missing` or `overlap-below-floor`, and the exit status stays 0.
  The exit statuses are those of `discover`; on any error nothing is recorded, though a graph file the run created stays, with no revision.
  Without `--graph`, `discover` runs exactly as before and creates no file.
- `noetaxis graph show --graph <FILE>`, `noetaxis graph accept <KEY> --graph <FILE>` and `noetaxis graph reject <KEY> --graph <FILE>` read and decide on a graph file that `discover --graph` recorded into or an import wrote; they open no source, and a missing file is an error with nothing created.
  Opening a file migrates one of an older schema version and refuses one of a newer version, unchanged, with the version found and the one supported.
  `graph show` writes one JSON document on stdout, followed by one newline, with keys in this order, as `src/graph.rs` writes them:

  ```text
  show: {"schemaVersion":..,"source":..,"revision":..,"observedAt":..,"relationships":[{"key":..,"from":{"table":..,"column":..},"to":{"table":..,"column":..},"status":..,"decision":..,"decidedBy":..,"decidedAt":..,"confidence":..,"cardinality":..,"kind":..,"stale":..,"conflicts":[{"reason":..,"revision":..}]}],"entities":[{"name":..,"table":..,"status":..,"confidence":..,"belongsTo":[..],"hasMany":[..],"hasOne":[..]}]}
  ```

  `source` is the source the graph holds, and `revision` and `observedAt` those of its latest recording run, all three `null` before the first.
  The relationships are those of the latest run and every decided one, even one the latest run no longer found, by confidence descending, then key ascending; `status` is `declared` or `inferred` as discovery found it, or `approved` once a user decided, and then `decision` (`accepted` or `rejected`), `decidedBy` (`cli`, or `import:verdicts.json` for a verdict of an imported folder) and `decidedAt` are set and the confidence, cardinality and kind are those it had when decided.
  `confidence` and `cardinality` are `null` for an approved relationship whose decision holds no facts, one known only by its key, such as a rejected verdict whose relationship relationships.json no longer lists; it sorts after every scored relationship, then by key.
  `stale` is true when the latest run recorded a conflict for it, and `conflicts` lists every conflict recorded for it, by revision.
  The entities are those of the semantic model the latest run recorded, so a decision shapes them from the next recording run on, and a rejected relationship then gives no association.
  The same graph state prints the same bytes.
  `graph accept` and `graph reject` record the decision by `relationshipKey`, by `cli` at the current time, and write one line `{"key":..,"status":"approved","decision":..}`; a later decision on the same key counts, and both are kept.
  A key that names no relationship of the graph, or more than one, is one `error:` line naming the key with exit status 1, and the graph is unchanged; a relationship known only by its key has no facts to decide on and is refused with status 1, the graph unchanged.
  The three exit 0 on success or an output closed early, 1 on an error with one `error:` line and nothing on stdout, and 2 on a usage error, such as no `--graph` or no `KEY`; their long help lists the output form and these statuses.
- `noetaxis graph import-datactx <DIR> --graph <FILE> [--source <NAME>]` imports the `.datactx` folder `DIR` that the oracle's `inspect` wrote into a graph file, as one new revision with its decisions and glossary terms ([ADR 0015](docs/decisions/0015-datactx-import-and-portable-graph-export.md)).
  It reads exactly five files of `DIR`, by name: `schema.json`, `relationships.json` and `semantic-model.json`, which are required, and `verdicts.json` and `glossary.json`, read when they exist.
  It never opens any other file or folder in `DIR`, such as the derived `term-embeddings.json`, `semantic-model.yaml`, `inspect-summary.md`, `okf/` and `evals/`, so their presence or content changes nothing, and it writes nothing into `DIR` or beside it.
  It reruns no discovery and opens no source; every file is read, parsed and checked, the references between files included, before the graph file is opened or created.
  Tables and columns are recorded `observed`, relationships, entities, dimensions and measures `inferred`, and glossary entries as glossary terms `generated`, whatever their `source` names.
  Each verdict of verdicts.json becomes a decision recorded by `import:verdicts.json`, so its relationship shows `approved` with the decision `accepted` or `rejected`, even one relationships.json no longer lists; a relationship without a verdict stays `inferred`.
  Every imported node and edge carries the property `importedFrom`, `{"file":..,"generatedAt":..}`, the file it came from and that file's `generatedAt`, which `graph export` prints.
  The revision and the decisions take schema.json's `generatedAt` as their time and a glossary term glossary.json's, or the revision's when that file has none, so the same folder always gives the same graph.
  `--source <NAME>` is the source the graph is bound to, by default the name of the directory that holds `DIR` once resolved, such as `shop` for `data/shop/.datactx`; a graph bound to the same source gets a new revision, and one bound to another source is refused.
  It writes one line, `{"source":..,"revision":..,"relationships":..,"entities":..,"decisions":..,"glossaryTerms":..}`: the bound source, the number of the new revision, the relationships and entities it holds, and the decisions recorded and glossary terms stored.
  A folder missing a required file is one line `error: <DIR>/<file>: no such file: ...`, and a file that is not valid JSON, has the wrong shape, declares a version (a top-level `version`, `schemaVersion` or `formatVersion`; the format has none), refers to what another file does not hold, or, outside verdicts.json, has an item with a `status`, `decision` or `verdict` key is one line `error: <DIR>/<file>: <json path>: <reason>`.
  The import is one transaction, so a failed import leaves the graph unchanged.
- `noetaxis graph export --graph <FILE>` writes the graph in its portable form: one JSON document, pretty-printed with two-space indentation, followed by one newline, with keys in this order, which [docs/graph-export-format.md](docs/graph-export-format.md) specifies field by field:

  ```text
  export: {"format":"noetaxis-graph","formatVersion":1,"graphSchemaVersion":3,"source":..,"revisions":[{"number":..,"observedAt":..,"nodes":[..],"edges":[..],"conflicts":[..]}],"decisions":[{"key":..,"relationship":..,"verdict":..,"recordedBy":..,"decidedAt":..,"facts":..,"node":..}],"items":[..]}
  ```

  It holds every revision with its nodes, edges and conflicts, the whole decision history with each relationship as decided, and the items, each with every property, `importedFrom` included; the same graph prints the same bytes.
- `noetaxis graph import <FILE> --graph <FILE>` reads a document that `graph export` printed into an empty graph file.
  The whole document is read and checked before the graph file is opened or created: invalid JSON, a wrong shape, a `format`, `formatVersion` or `graphSchemaVersion` other than the build's, and status `approved` on a node, an edge or an item outside the decision history are one line `error: <FILE>: <json path>: <reason>`, a version error naming the version found and the one supported.
  A graph file that holds a source, a revision, a decision or an item is refused, since a document is never merged into another graph.
  The import is one transaction that writes every revision, every decision of the history with its recorded-by and time, and every item, so a failed import leaves the graph unchanged, and `graph export` of the new graph prints the same bytes as the export the document came from.
  It writes one line, `{"source":..,"revisions":..,"decisions":..,"items":..}`, the bound source or `null` and the number of revisions, decisions and items written.
- The two imports create the graph file when it does not exist, in a parent directory that must exist, and `graph export` needs an existing file; a path inside a `.datactx` folder is refused for all three with nothing created.
  The three open no source and exit 0 on success or an output closed early, 1 on an error with one `error:` line naming the file at fault, nothing on stdout and the graph unchanged, and 2 on a usage error, such as no `--graph`, no `DIR` or no `FILE`, with nothing opened; their long help lists the output form and these statuses.
- `noetaxis model <PATH>...` prints the semantic model of its sources, `noetaxis resolve --term <TERM> <PATH>...` the catalog terms a business term names, and `noetaxis metric --metric <NAME> [--dimension <NAME>]... <PATH>...` the SQL a measure compiles to, grouped by the dimensions in the order given.
  Each takes paths, opens one session and takes the five limit flags and `--row-budget` exactly as `profile` and `discover` do, runs the core's `prepare` in that session, and stores nothing; its output holds no exactness and no observation.
  Each also takes two curation flags, listed under `Curation` in its help, and reads and parses both files before any source is opened:
  - `--verdicts <FILE>` - a JSON object with an optional `verdicts` object mapping relationship keys, as `discover` prints them, to `"accepted"` or `"rejected"`, and an optional `overrides` array of relationships in the form `discover` prints them (`from`, `to`, `confidence`, `cardinality`, `signals` and an optional `key`, which must then be the relationship's own key; `kind`, `provenance` and `observedAt` are accepted and ignored, since an override is always inferred, with the provenance `override`).
    A rejected relationship gives no association, and its columns are no longer keys; an override adds the relationship or replaces the inferred one with the same key.
  - `--glossary <FILE>` - a JSON object whose `entries` is an array of glossary entries, other keys ignored, or a bare array of them; each entry has a `term`, a `definition`, `synonyms`, a `mapsTo` of a `table` and an optional `column`, a `confidence` from 0 to 1 and an optional `source`.
    The entries themselves are read with the lenient field rules of the oracle's `parseGlossary`.

  A curation file that cannot be read, is not valid JSON or does not have its shape is an error naming the file, and for a parse error the JSON path at fault, as `error: <file>: $.overrides[0].confidence: <reason>`, never an empty curation.
  An override that names no table of the sources is the same error, as `error: <file>: $.overrides[0].from.table: no table of the source is named <name>`, reported once the sources are open and their tables discovered, before any table is profiled.
  That is stricter than the oracle, which reads `verdicts.json` and `glossary.json` with an unchecked cast of `JSON.parse`.
  `model` and `resolve` each write one JSON document on stdout, followed by one newline, with keys in this order, as `src/semantic.rs` writes them:

  ```text
  model:   {"entities":[{"name":..,"table":..,"description":..,"synonyms":[..],"dimensions":[{"name":..,"column":..,"kind":..,"grain":..,"values":[..],"description":..,"synonyms":[..]}],"measures":[{"name":..,"agg":..,"column":..,"grain":..,"description":..,"synonyms":[..]}],"belongsTo":[..],"hasMany":[..],"hasOne":[..]}]}
  resolve: {"matches":[{"term":..,"kind":..,"target":{"entity":..,"table":..,"column":..,"metric":..},"resolvesTo":..,"score":..}]}
  ```

  An optional key is written only when it is set: an entity's `description`, a dimension's `grain`, `values`, `description` and `synonyms`, a measure's `column`, `description` and `synonyms`, and a target's `column` and `metric`.
  Entities are in table order, the tables of data files in argument order, and the oracle's `generatedAt` is not printed, so the same inputs print the same bytes.
  `resolvesTo` is the oracle's `formatTarget` (the metric, else `table.column`, else the table); `resolve` prints at most five matches, and a term that shares no word with the catalog prints `{"matches":[]}` and exits 0.
  `metric` writes the SQL on one line followed by one newline, a read-only query that `noetaxis query` runs on the same sources; a refusal, such as a fan-out, an ambiguous join, a table not joinable in one hop or an unknown metric or dimension, writes nothing on stdout and the compiler's reason as one `error:` line on stderr.
  The three exit with the statuses of `profile` and `discover`: 0 on success or an output closed early, 1 on an error, a curation file that cannot be read or parsed included, and for `metric` also on a refusal, 2 on a usage error, 3 for `--max-rows` and 4 for `--statement-timeout-ms`; on any error stdout is empty and stderr holds one `error:` line.
  Their long help lists the output form and these statuses.
- `noetaxis eval engine [--dataset <DIR>] [--cases-file <FILE>] [--glossary <FILE>]` grades what the engine derives from a dataset directory against a case file, as the oracle's `npm run eval:engine` does, with the same defaults, `evals/dataset` and `evals/cases/engine.json`, and no glossary by default; it also takes the five limit flags and `--row-budget`.
  The case file is a JSON array of case objects, each with a string `id` and `kind` and the oracle's camelCase fields, unknown fields such as `describe` ignored; it and the glossary are read and parsed before anything else is opened, and a file that cannot be read or parsed is one `error: <file>: ...` line, never an empty suite.
  The dataset's top-level `.csv`, `.parquet` and `.json` files, in any case, are read in one embedded DuckDB session in ascending file-name order, compared as bytes, not in the order the file system lists them, and prepared as `model` prepares them without `--verdicts`; no cached artifact is read and nothing is written, no report file included.
  The report is one line per case in case order, `<id>`, a tab, `pass`, `fail` or `error`, a tab and the first line of the detail; then each detail of several lines in full; then an empty line and the oracle's summary line, `engine: <passed>/<total> passed (<percent>%)`, followed by `, <n> failed` and `, <n> errored` when they are not zero.
  It exits 0 only when every case passed, and 1 after the whole report when a case failed or could not be graded, as the oracle's `runEval` does; it also exits 1 with one `error:` line and nothing on stdout when an input cannot be read or parsed, the dataset directory holds no data file or a statement fails, and 2, 3 and 4 as `profile` does.
  Its long help lists the output form and these statuses.
- Every command that opens a source accepts a `postgres://` or `postgresql://` URL, with the password in the URL or, so it never has to be on the command line, in `PGPASSWORD`; no output or message ever holds it.
  The Postgres connector is built with `PostgresConnector::from_url` from the URL exactly as given, named by its detected name.
  That is the one engine-specific constructor the CLI calls, because detection keeps only the URL's scheme, host and path, so the detected configuration no longer holds the user, the password, `sslmode` or `sslrootcert` the connector needs.
- `noetaxis query --route <PATH>... <SQL>` prints the routing decision as `engine:`, `source:` or `sources:`, and `reason:` lines and exits without running the query.
- `noetaxis query` takes five limit flags, defined in `src/limits.rs` and listed under `Limits` in `noetaxis query --help`:
  - `--max-batch-rows <N>` - the most rows of one batch read from the engine, in rows, 8192 by default; it bounds memory, and a query that succeeds prints the same rows at any size.
    On SQLite, though, a column's type comes from the first batch, so a column whose first batch holds only NULL, or a storage class that a later row does not share, can fail the query with a smaller batch.
  - `--max-rows <N>` - the most rows the result may print, in rows, no limit by default.
  - `--statement-timeout-ms <MS>` - the longest the query may run, in milliseconds, no timeout by default.
    On SQLite and DuckDB the time counts from the start of the query until its last row is printed.
    On PostgreSQL the server times each fetch of `--max-batch-rows` rows on its own, so a result fetched in several batches can run longer in total.
  - `--duckdb-memory-limit <SIZE>` - the most memory embedded DuckDB may use, a whole number followed by B, KB, MB or GB (counting by 1000) or KiB, MiB or GiB (counting by 1024) in any case, 4GiB by default.
  - `--duckdb-threads <N>` - the most threads embedded DuckDB runs a query on, 4 by default.

  Without any of them, the query runs with `QueryOptions::default()` and the default `DuckDbLimits`, so behavior and output are unchanged.
  Every value is parsed by a typed clap value parser, so a zero count, a non-numeric timeout or a malformed memory size is a usage error with exit status 2 before any source is opened.
  The two `--duckdb-*` flags are refused with a one-line `error:` and exit status 1 when the query runs on SQLite or PostgreSQL; with `--route` every limit is accepted and ignored.
- `noetaxis query` exits with these statuses, which its long help lists under `Exit status:`:
  - 0 - the query printed every row of its result, or `--route` printed the decision, or the reader closed the output early.
  - 1 - an error, such as a source that cannot be read, a refused statement or a failed query, reported as one `error:` line on stderr.
  - 2 - a usage error, such as an unknown flag or an invalid flag value; nothing is opened.
  - 3 - the row limit of `--max-rows` was reached: stdout holds the header and exactly that many rows, and stderr holds `error: row limit of N reached: the result was cut off` and a hint naming `--max-rows`.
  - 4 - the statement timeout of `--statement-timeout-ms` was exceeded: stderr holds `error: statement timeout of MS ms exceeded`, and stdout holds at most the header and the rows printed before the timeout.

  The rows printed before a limit is hit are flushed before the notice is written.
- `src/source.rs` detects each argument: a `postgres://` or `postgresql://` URL by its prefix, named by its scheme, host and path only, so its userinfo, query string and fragment, and any password in them, are dropped; a SQLite database or a DuckDB database file by its first bytes, whatever its extension; then a `.csv`, `.parquet` or `.json` file by its extension.
  A mix the router refuses, such as a SQLite database with a CSV file, or a PostgreSQL URL with a local file, is a one-line `error:` and exit code 1.
- `noetaxis daemon` (`src/daemon_client.rs`) is the minimal client of a running `noetaxisd`, over session protocol version 1 ([ADR 0019](docs/decisions/0019-local-transport-and-local-authentication.md), [docs/protocol/v1.md](docs/protocol/v1.md)): `workspace list|show|create|rename`, `session list|create|close`, `source register|list|show|remove|discover`, `attach <SESSION_ID>`, `snapshot <WORKSPACE_ID>` and `follow <WORKSPACE_ID> [--after <SEQ>]`.
  It finds the daemon through the `listen-address` and `local-token` files of the state directory, chosen by `--state-dir`, else `NOETAXIS_STATE_DIR`, else the platform default of `noetaxisd`, with `--address` and `--token-file` overriding either file; the token is read only from a file, sent only in the `Authorization` header and never printed.
  Each invocation opens one connection and negotiates the version first.
  A mutating command sends `--idempotency-key <KEY>`, or a fresh random key it prints as `idempotency-key <KEY>` before the request, so the same command again with that key returns the first result.
  Its lines are those of the daemon's administrative commands where they print the same records (`ok <ID> seq=<N>`, `ok <ID> unchanged`, `workspace <ID> seq=<LAST_SEQ> name=<NAME>`, `session <ID> <open|closed>`), and `snapshot` prints `snapshot <WORKSPACE_ID> seq=<N>` and the records as they stand at event N, its sources among them; `attach` prints `attached <SESSION_ID>`, the snapshot and `detached <SESSION_ID>`, and changes no state.
  `source register <WORKSPACE_ID> <NAME> <LOCATION>` registers a source ([ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md), [ADR 0022](docs/decisions/0022-workspace-graph-location.md)) and prints `ok <ID> seq=<N>` and its source line, `source <ID> <KIND> name=<NAME> location=<LOCATION>` with the password-free location the daemon keeps; `source list <WORKSPACE_ID>` prints the source line of each source in registration order.
  Without `--kind <sqlite|duckdb|csv|parquet|json|postgres>`, the kind is detected by `source::protocol_kind` with the rules of `src/source.rs`, a directory needing `--kind`; a local path is made absolute before it is sent, and a PostgreSQL URL is sent as given, the daemon moving a password in it to its secret backend.
  `--password-env <VAR>` and `--password-file <PATH>` instead name the daemon's variable or the owner-only file the daemon reads the password from each time it connects; the client never reads either.
  `source show <SOURCE_ID>` prints the source line, `credential <env|file|stored> <NAME|PATH|BACKEND>` when it has a password reference, and once discovered `graph revision=<R> tables=<T> relationships=<K>`, a `table <SCHEMA>.<NAME>` line per table and a `relationship <FROM>-><TO> <KIND> <STATUS> [confidence=<C>]` line per relationship of the latest revision.
  `source remove <SOURCE_ID>` prints `ok <ID> seq=<N>`, and `source discover <SOURCE_ID>` prints `ok <ID> seq=<N> revision=<R> tables=<T> relationships=<K>`; both are mutating commands with an idempotency key.
  No line ever holds a password.
  `follow` prints `following <WORKSPACE_ID> after=<SEQ> latest_seq=<N>`, then `event <SEQ> <TYPE> <SUBJECT_ID>` for each event after the cursor, the retained ones and then the live ones; it drops any event whose sequence number is not greater than the last one printed and skips an event or a message of a type it does not know with a `note:` line on stderr.
  Every failure is one `error:` line on stderr, starting with the protocol error code when the daemon refused the request, such as `resnapshot_required` for a cursor outside the retained events, or with the close reason and the last sequence number to follow again from when the daemon closed the stream, and exit status 1; a usage error is status 2.

Its tests spawn the built binary (`env!("CARGO_BIN_EXE_noetaxis")`) on the committed fixtures.
`tests/limits.rs` runs the limit flags on a CSV file, the SQLite fixture and the DuckDB database fixture: the row limit with status 3, the statement timeout with status 4, the DuckDB limits as the session reports them, `--max-batch-rows` that leaves the rows printed unchanged, a SQLite column typed by its first batch that fails with a smaller batch, invalid values refused with status 2, and the `--duckdb-*` flags refused on SQLite; `tests/postgres.rs` runs the row limit and the statement timeout on the PostgreSQL fixture.
`tests/profile.rs` runs `profile` on the CSV fixtures, checking every field of every column, the argument order of the tables and that a second run prints the same bytes, and on every file of `evals/dataset-hard`; it also covers a missing file with status 1, no path with status 2, the `--duckdb-*` flags refused on SQLite, and the statement timeout with status 4 for `profile` and `discover` on a large CSV file it writes under `CARGO_TARGET_TMPDIR`.
It checks that every statistic of `evals/dataset` is exact under the default budget, that a lowered `--row-budget` profiles the larger tables of `evals/dataset-hard` on samples, marked sampled with a sample size and the same bytes on a second run, and that an invalid budget is a usage error.
`tests/discover.rs` runs `discover` on the CSV fixtures, which yield exactly `payments.user_id->users.id` and `events.user_id->users.id` with confidence 100, and on `evals/dataset-hard`, where it reads the relationship cases of `evals/cases/engine-hard.json` at test time and asserts every expected edge at or above its `minConfidence` and no edge a case marks absent; it also covers a lowered `--row-budget`, the refusal of a PostgreSQL URL with a local file as cross-source with status 1, the error and usage statuses and the help.
`tests/sources_intelligence.rs` runs `profile` and `discover` on every local source kind and checks the whole document shape: the SQLite fixture with native kinds, its three declared foreign keys with constraint provenance, its composite foreign key as an observation and a lowered budget; a DuckDB database file; and CSV, Parquet and JSON files together, whose relationships are all inferred.
`tests/model.rs` runs `model` on `evals/dataset` and `evals/dataset-hard`: the entities, measures and associations, the same bytes on every run, the descriptions and synonyms that `--glossary` adds, a `--verdicts` file rejecting a printed relationship key that removes its association, a malformed curation file named in one error line, a curation file read before any source is opened, `--row-budget` accepted by `model`, `resolve` and `metric`, and the row limit and statement timeout with statuses 3 and 4 for the three.
`tests/resolve.rs` resolves every term case of `evals/cases/engine.json` on `evals/dataset` and of `evals/cases/engine-hard.json` on `evals/dataset-hard` with `evals/glossary-hard.json`, and checks that a business word reaches an opaque measure only with the glossary and that a term sharing no word prints an empty list with status 0.
`tests/metric.rs` compiles or refuses every metric case of both case files, refusals with nothing on stdout, one `error:` line and status 1, and runs a compiled metric through `noetaxis query`.
`tests/eval.rs` runs `eval engine` on both datasets and asserts 18/18 and 25/25 with status 0, and, with case files it writes under `CARGO_TARGET_TMPDIR`, a failing case with status 1 while the other cases are still graded, one failure for each grading rule (an absent edge that is inferred, a `minConfidence` of 101, an entity with a missing measure, an `expectRefusal` metric that compiles, a wrong `resolvesTo` and an unknown kind), a case that cannot be graded, and malformed or missing inputs.
`tests/graph.rs` records `discover --graph` of `evals/dataset-hard` into a graph file under `CARGO_TARGET_TMPDIR`, accepts `inv.acct_id->acct.id`, rejects `inv_staging.acct_id->acct.id`, records again and reads `graph show`: both decided relationships `approved` with their decisions unchanged, every other one `inferred`, `Acct` without `InvStaging` among `hasOne`, the documented key order, the same bytes on two runs and the WAL header bytes; it also covers a removed column reported as `conflict: <key>: endpoint-missing` and shown stale, the `.datactx` refusal with nothing created, an unknown key refused with the graph unchanged, a newer schema version refused with the file unchanged, missing graph files, `discover` without `--graph` creating no file, usage errors and the help.
`tests/graph_import.rs` runs `graph import-datactx`, `graph export` and `graph import` on `.datactx` folders it writes by hand under `CARGO_TARGET_TMPDIR` in the shape the oracle writes for `evals/dataset-hard`, with the rejected relationship missing from relationships.json and the committed `evals/glossary-hard.json` copied as glossary.json; it never runs the oracle.
It checks the status of each kind, the verdicts as approved decisions recorded by `import:verdicts.json` with their provenance, the 12 generated glossary terms, the same bytes from two imports of one folder, derived files that change nothing, and the listing and bytes of the folder and its parent unchanged after a successful and a failed import.
It checks that a truncated glossary.json or verdicts.json after valid files, a file declaring a version, a folder missing a required file, a graph bound to another source and approval claims outside verdicts.json are each one `error:` line with status 1 and the graph that held a revision and a decision unchanged.
It round-trips an imported graph with two revisions and its decision history, and a discovered graph with a conflict, through `graph export` and `graph import` to byte-equal exports and `graph show` output, and checks the version fields of the export, refused documents that leave the target unchanged or uncreated, a document never merged, the `.datactx` refusal, usage errors with status 2 and the help.
The PostgreSQL tests in `tests/postgres.rs` spawn it against the fixture server and follow [the fixture rule](#the-postgresql-fixture) through the core's support module, which they include by `#[path]`; for that module, `tokio` and `tokio-postgres` are dev-dependencies of the CLI, `tokio-postgres` only there.
They also run `profile` and `discover` on the fixture, as its `postgres` role and as `noetaxis_reader`: every table exact, the declared foreign keys of the fixture with their constraint names beside the inferred `statements.account_id->accounts.id`, the `permission-denied` observation of `ledger.payroll` for the reader, a lowered `--row-budget` that samples `analytics.events`, and the password, plain or percent-encoded, in no output of a successful run, a run with an observation or a failing run.
`graph_artifacts_of_a_postgres_source_never_hold_the_password` runs `discover --graph`, `graph show` and `graph export` on the fixture as `noetaxis_reader`, with the password in the URL's userinfo, in its `password` parameter and in `PGPASSWORD`, and checks that the password, plain or percent-encoded, and the superuser's password are in none of their stdout and stderr, the raw bytes of the graph file and of its `-wal` and `-shm` files when they exist, and the exported document, after checking that the graph holds what discovery found.
`tests/daemon_client.rs` drives the built `noetaxis daemon` against a real `noetaxisd run`, the sibling binary described under [Verification](#verification), each test on its own state directory under `CARGO_TARGET_TMPDIR` (named by the daemon's `tests/scratch_support/mod.rs`, included by `#[path]`) and its own ephemeral port, waiting on the readiness line and never on a fixed sleep: the help of the group, workspaces and sessions listed, created, renamed and closed as `noetaxisd workspace show` reports them, `attach` and `snapshot` printing the sequence number and changing nothing, `follow` printing live events and then replaying from its cursor after a daemon restart with each sequence number once, a cursor older than `--event-retention` answered with `resnapshot_required` and status 1, the same idempotency key twice returning the same ID and sequence number, and a wrong token file giving one `unauthenticated` error line that holds no token.
`tests/daemon_source.rs` drives `noetaxis daemon source` the same way, on the CSV files of `fixtures/data` and the core's SQLite fixture read in place, with `NOETAXIS_SECRET_BACKEND=file` so no test touches an OS keyring: the help listing the five subcommands and the register flags, sources registered, listed, shown and removed with their events as `noetaxisd workspace show` reports them, the same idempotency key twice returning the same ID and sequence number, refused registrations and an unknown or removed source each printing one `error:` line starting with the protocol code with status 1 and changing nothing, usage errors with status 2, `discover` printing its counts and `show` the recorded graph with `payments.user_id->users.id` and `events.user_id->users.id`, and `snapshot` and `follow` printing a source and a later registration.
The unit tests of `src/daemon_client.rs` cover the duplicate suppression by sequence number (`daemon_client::tests::the_cursor_drops_every_event_whose_sequence_number_is_not_greater`), unknown event types and stream messages skipped with a note, the resnapshot answer and closes ending the stream with their code, one-line errors, the state directory rule and generated keys.

### `crates/noetaxis-daemon`

The daemon crate: a library and the binary `noetaxisd` ([ADR 0016](docs/decisions/0016-daemon-crate-boundary-and-process-model.md)).
It enables the core's `sqlite`, `duckdb`, `postgres` and `graph-store` features unconditionally, the same four as the CLI, and has no features of its own; `graph-store` writes the graph file of each registered source ([ADR 0022](docs/decisions/0022-workspace-graph-location.md)).
Beside the core and `noetaxis-protocol` it depends on `tokio`, `clap`, `rusqlite`, `getrandom`, `serde`, `serde_json`, `thiserror`, `axum`, `hyper`, `hyper-util`, `subtle`, `tracing` and `tracing-subscriber` through the workspace pins, and on macOS only, under `[target.'cfg(target_os = "macos")'.dependencies]`, on `security-framework` for the Keychain secret backend; its manifest entry adds the `tokio` features `rt-multi-thread`, `sync` and `macros` to the pinned `rt`, `net` and `time`, so the root pin and the core's own builds keep their features.
`rusqlite` is the root pin unchanged, the one the core's `sqlite` and `graph-store` features use, and `getrandom` 0.4 was already in `Cargo.lock` through `ahash`, so the store adds no package and no second SQLite.
`axum` is pinned with `default-features = false` and the features `http1`, `json`, `tokio` and `ws`, `hyper` gets `server` and `http1` and `hyper-util` gets `tokio` and `service` in the daemon's manifest, and `subtle` compares the local token; [technology-evaluation.md](docs/architecture/technology-evaluation.md), section 12, "The session protocol milestone", records their versions, licenses, MSRVs and the capabilities relied on.
`tracing` is pinned with only `std` and `tracing-subscriber` with only `fmt`, so no `log` bridge, ANSI, `json` or `env-filter` is compiled, and `security-framework` without its default features; "The source registry milestone: logging and secret storage" in the same document records them.
Its tests also use `hyper` (`client`, `http1`), `hyper-util` (`tokio`), `http-body-util` and `tokio-tungstenite` (`handshake`) as dev-dependencies, to talk to a real daemon.
It holds the daemon's async runtime, its workspace store and its network dependencies, which never reach the core; the CLI's client transport is its own, on the protocol crate.
The minimal client is the `noetaxis daemon` group of subcommands of the CLI (see [`crates/noetaxis-cli`](#cratesnoetaxis-cli)), on the `noetaxis-protocol` crate, never on this one.

- `execution` (`src/execution.rs`) - the execution host, which runs a routed read-only query for async callers; its module documentation is the specification of the threads, the limits and the queued state, the hand-off, cancellation and the errors.
  `ExecutionHost::new(Limits, Handle)` makes a host on a Tokio runtime, and `ExecutionHost::submit(QueryRequest)`, a request of `SourceConfig` sources, SQL and `QueryOptions`, returns an `Execution` at once.
  Every connector call of an execution, routing with `noetaxis_core::route`, `Connector::from_configs` for the routed engine, `connect`, `cancel_handle`, `execute` and reading the batches, runs in one `tokio::task::spawn_blocking` closure that owns the connection and its stream from open to close.
  A PostgreSQL source is a `SourceConfig` whose location holds no password and whose credential is a `Secret`.
  Batches reach the caller over a bounded channel of `HANDOFF_BATCHES` (2) batches, sent with `blocking_send`, so a slow caller holds back the engine; the result schema is published before the first batch.
  The state is a `watch` channel of `ExecutionState`: `Queued`, `Running`, then one of `Completed`, `Failed` with the core's `Error` unchanged, or `Cancelled`; `Execution::state`, `started`, `finished`, `schema` and `next_batch` read it.
  `Limits::new(per_daemon, per_source)` takes two `NonZeroUsize`, so a zero limit cannot be written, 8 and 4 by default; the per-source key is the `SourceConfig` name.
  An execution takes a Tokio semaphore permit of each of its sources in sorted name order, then one of the daemon; `submit` takes every permit that is free at once, so an execution is `Queued` only while it waits on a limit, and the permits are released when the blocking closure ends, before the terminal state.
  `Execution::cancel`, a clonable `ExecutionCancel` and dropping the `Execution` cancel it: a sticky flag ends a queued execution without opening a source and wakes a producer waiting on a full hand-off, and the connector's `CancelHandle` is called on a blocking thread every `CANCEL_INTERVAL` (10 ms) until the execution ends, because one interrupt can arrive before the statement starts and be lost.
  Only the engine's `Error::Cancelled` after a cancel ends `Cancelled`; any other error, such as `Error::ReadOnly`, `Error::Timeout` or `Error::RowLimit`, ends `Failed`.
  States live in memory only.
- `state_dir` (`src/state_dir.rs`) - where the daemon keeps its state, and the lock one daemon holds on it ([ADR 0017](docs/decisions/0017-workspace-store-and-state-directory.md)).
  `resolve` is a pure function over the flag, the environment values and the `Platform`: the `--state-dir` flag, else `NOETAXIS_STATE_DIR` (`STATE_DIR_VAR`), else `$HOME/Library/Application Support/noetaxis` on macOS and `$XDG_STATE_HOME/noetaxis`, else `$HOME/.local/state/noetaxis`, on Linux and other Unix systems; an empty value counts as absent, an `XDG_STATE_HOME` that is not absolute is ignored, an empty flag is refused and a default without `HOME` is a structured error.
  The directory is created 0700 and every file in it 0600, with the mode set again after creation so a permissive umask cannot widen it.
  It also holds `graphs/` (`GRAPHS_DIR`), one graph file per discovered source, and, with the file secret backend, `secrets/`, both 0700.
  `StateDirLock::acquire` takes an exclusive `File::try_lock` on `noetaxisd.lock` (`LOCK_FILE`) and fails at once with `StateDirError::Locked` when another holder has it; the kernel releases it when the process ends, however it ends.
- `id` (`src/id.rs`) - the IDs the daemon mints ([ADR 0018](docs/decisions/0018-identity-format-and-event-sequence.md)): `<prefix>_<body>`, the prefix one of `ws`, `ses`, `blk`, `evt`, `src`, `qry`, `art`, `dev` and `enr` (`IdKind::prefix`), the body 26 characters of lowercase Crockford base32 encoding 48 bits of Unix milliseconds and 80 bits from `getrandom::fill`.
  IDs are opaque, and the typed IDs (`WorkspaceId`, `SessionId`, `BlockId`, `EventId`, `SourceId`, `ArtifactId`) parse strictly per kind.
- `store` (`src/store.rs`, `src/store/`) - the workspace store, `store.sqlite3` (`DATABASE_FILE`) in the state directory, one SQLite database in WAL mode; its module documentation is the specification of the open sequence, the settings, writes, checkpoints, reads and backups ([ADR 0017](docs/decisions/0017-workspace-store-and-state-directory.md)).
  `Store::open` creates the database file 0600 before SQLite opens it, reads the recorded version before any write, refuses a newer one with `StoreError::NewerVersion` (found and supported) and a database without a store schema with `StoreError::NotAStore`, both unchanged, then sets `journal_mode=wal`, `synchronous=FULL`, foreign keys, the busy timeout, `wal_autocheckpoint` and `journal_size_limit`, and applies each missing step of `MIGRATIONS` (`src/store/migrations.rs`) in its own immediate transaction that records it in `schema_migrations`.
  It keeps workspaces, sessions, blocks (an SQL or a Table type fixed at creation, a lifecycle state and a version that advances on every change of either) and events (`src/store/records.rs`); every write is one `BEGIN IMMEDIATE` transaction that mints its IDs into the never-deleted `minted_ids` ledger, changes the state and inserts exactly one event with the workspace's next sequence number.
  One writer and one read-only connection, each behind a `Mutex`; a write leaving the WAL above `WAL_TRUNCATE_THRESHOLD_BYTES` attempts a non-waiting `wal_checkpoint(TRUNCATE)`, so the WAL stays within `WAL_SIZE_BOUND_BYTES` once no reader holds an old snapshot.
  `Store::backup` writes a consistent copy with `VACUUM INTO` from its own read-only connection into a new or empty file created 0600.
  Migration step 2 adds the `idempotency_keys` table ([ADR 0020](docs/decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md)).
  Migration step 3 replaces the never-written `sources` table of step 1 with one whose rows belong to a workspace for their whole life, with a name unique in the workspace, one of the six kinds `sqlite`, `duckdb`, `csv`, `parquet`, `json` and `postgres`, the password-free location and a `credential` that is `NULL` or the JSON text of a secret reference, never a secret ([ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md)); so `SCHEMA_VERSION` is 3, and version 1 and 2 stores are migrated forward with their data.
  `register_source`, `remove_source` and `record_source_discovery` each write one event, `source.registered` and `source.removed` with the source's name and kind, `source.discovered` with the recorded revision and the counts of tables and relationships; a removed source's row is deleted, its ID staying in `minted_ids`.
  The four session mutations and the three source writes have keyed variants (`create_workspace_keyed`, `rename_workspace_keyed`, `create_session_keyed`, `close_session_keyed`, `register_source_keyed`, `remove_source_keyed`, `record_source_discovery_keyed`) that look the key up in the same `BEGIN IMMEDIATE` transaction: the same request fingerprint returns the stored response and changes nothing, another fingerprint fails with `StoreError::IdempotencyKeyReused`, and a new key is written with the change and its event in one transaction; a failed write stores no key.
  `Store::snapshot` reads a workspace with its sessions, blocks and sources in one read transaction, its `last_seq` the snapshot's sequence number, and `Store::events_after` returns the events after a cursor in order, or `EventsAfter::TooOld` when retention deleted events right after it.
  `Store::with_event_retention` keeps the last N events of each workspace, deleted in each write transaction together with the idempotency keys at or below the same position; the administrative commands open the store without a count and delete nothing.
  The `queries`, `artifacts`, `devices` and `enrollment_tokens` tables exist and are not used yet.
- `control` (`src/control.rs`) - the workspace and session commands, read one per line by the foreground run and built from arguments by the administrative commands, and every line `noetaxisd` prints for them: `ok <ID> seq=<N>`, `ok <ID> unchanged`, `error: <MESSAGE>` with control characters escaped, the readiness line with the listening address and the `workspace`, `session` and `event` record lines.
- `service` (`src/service.rs`, `src/service/stream.rs`) - the operations of session protocol version 1 over the store, with no transport: negotiation, listing, showing, creating and renaming workspaces, listing, creating and closing sessions, snapshots, attach and detach, the event stream subscriptions, and, in `service::sources` below, the sources of a workspace; it takes and returns the types of `noetaxis-protocol` and refuses with its structured `ErrorBody`.
  Every store call runs on a blocking thread through `tokio::task::spawn_blocking`.
  Each mutation takes an `IdempotencyKey` and runs as a keyed store write whose fingerprint is the canonical JSON text of the operation and its parameters, and a retry is answered with the stored response text.
  Attach and detach are presence of one `ClientConnection`, kept in memory, released when the connection is dropped, and never written to the store, so they change no session and record no event.
  A per-workspace advanced signal, a `watch` of the highest sequence number this process committed, is raised after every commit of the service and of the control lines, and carries no event.
  `Service::subscribe` answers a cursor before any event is sent, with `resnapshot_required` for a cursor older than the retained events or beyond the latest, and otherwise starts a subscription whose feeder task reads `Store::events_after` on a blocking thread and queues the events in order, so every event sent was read from the committed store and replay and live events share one cursor.
  A feeder wakes on the advanced signal and every `EXTERNAL_COMMIT_CHECK` (250 ms), which finds the commits of the administrative commands beside the daemon.
  The queue holds at most `EVENT_BUFFER` (1024) events; the feeder waits for room until the subscriber has taken its backlog, every event queued before the feeder caught up with the store, and after that an event that finds the queue full ends the subscription as `slow_consumer` ([ADR 0020](docs/decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md)).
- `service::sources` (`src/service/sources.rs`) - registering, listing, showing, removing and discovering the sources of a workspace; its module documentation is the specification of the kinds and locations, the credentials, the order of a registration and the graphs ([ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md), [ADR 0022](docs/decisions/0022-workspace-graph-location.md)).
  A `csv`, `parquet` or `json` location is an absolute file or directory, a directory being every file of that extension directly inside it, sorted by name, in one session; a `postgres` location is a URL, which the core's `PostgresConnector::from_url_with_env` splits into a password-free location and a password before anything is stored, fingerprinted, logged or recorded.
  A registration opens the source read-only through `noetaxis_core::route` on a blocking thread before its keyed write commits; a password given inline or as a `password` credential is then stored in the secret backend and the store keeps only the reference, and a refused registration keeps no source, event, key or secret.
  A PostgreSQL source opens with `PostgresConnector::from_config_with_env` and an empty environment, so the daemon never connects with its own `PGPASSWORD`.
  `SourceHost` holds the resolver, the redactor, the `graphs` directory and a lock per source that discovery and removal take.
  Discovery records the next revision of the source's graph file, `<state-dir>/graphs/<SOURCE_ID>.sqlite3`, with the core's `GraphStore::record_discovery`, then commits the `source.discovered` event with its key; a known key is answered before anything runs, so a retry records no second revision.
  Showing a source answers the latest revision of its graph, and removing one commits first, then deletes its stored secret and its graph file with the `-wal` and `-shm` files; `SourceHost::prepare` deletes, when `run` starts, the graph files and the file backend's `pw_` items of sources that no longer exist.
- `logging` (`src/logging.rs`) - the structured log of `run`: one JSON object per line on stderr with the keys `timestamp` (RFC 3339, UTC), `level`, `target`, `message` and `fields`, at `LogLevel` `error`, `warn` (the default), `info`, `debug` or `trace`, through a `tracing-subscriber` `fmt` subscriber with an event format and a writer of its own.
  Every line passes through the `Redactor`, which replaces each registered value, the local token and every resolved or stored password, plain and percent-encoded in upper and lower case, and the user information of every URL, with `[REDACTED]`.
  Only `run` installs it, so the one-shot commands write nothing but their answer or their one `error:` line, and a run at the default level that hits no warning writes nothing on stderr.
  The registration, its refusal with its code, discovery and its failure, removal, the secret backend selected and the listening address are logged at `info`.
- `secret` (`src/secret.rs`, `src/secret/`) - source credentials ([ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md)): the `SecretRef` the store keeps (`env` with a variable name, `file` with an absolute path of an owner-only regular file, or `stored` with a backend and an item ID), the `SecretBackend` trait with `store`, `read` and `delete`, its two backends, and the `Resolver`, which reads a reference and registers every value it reads or stores with the redactor.
  `keychain` (`src/secret/keychain.rs`, macOS only, the default there) keeps each item as a generic password of the user's Keychain with the service `noetaxisd`; `file` (`src/secret/file.rs`, the default elsewhere) keeps each item as a 0600 file in `secrets/` (0700) of the state directory and is weaker, the password being protected by the file mode alone.
  No error of the module holds a secret value.
- `local_auth` (`src/local_auth.rs`) - the local token, 32 random bytes from `getrandom` minted by each `run`, compared in constant time with `subtle`, with no `Display` and a redacting `Debug`, and `publish`, which writes the owner-only (0600) files `listen-address` and `local-token` of the state directory, each staged and renamed into place ([ADR 0019](docs/decisions/0019-local-transport-and-local-authentication.md)).
- `transport` (`src/transport.rs`, `src/transport/`) - the loopback listener and the protocol on it, the only code that knows axum, hyper or tungstenite.
  `Listener::bind` listens on a loopback TCP address only (`check_loopback`), and `serve` accepts connections and serves each as HTTP/1.1 with upgrades through one axum router whose state is the service and the connection's own `ClientConnection`.
  `auth` refuses every request without `Authorization: Bearer <token>`, the negotiation, the fallback and the WebSocket upgrade included, with 401 and `unauthenticated` before any route runs; `http` maps the paths of `noetaxis_protocol::local` to the service and answers every refusal as a structured error with the status of its code; `ws` serves `GET /v1/workspaces/{workspace_id}/events` as a WebSocket carrying one subscription in a task of its own, and ends it with the close code and reason of its `DisconnectReason`.
- `noetaxisd` (`src/main.rs`) - the binary, on the global `--state-dir <DIR>` flag, the `NOETAXIS_STATE_DIR` variable and the platform defaults above, all documented in `--help`.
  `run` refuses a `--listen` address that is not a loopback address before it touches the state directory, creates and locks the state directory, opens and migrates the store, builds a multi-threaded Tokio runtime, binds the listener on it and waits for the bound address with `oneshot` `blocking_recv`, writes the address and token files, then prints the readiness line `noetaxisd ready listen=<HOST:PORT> state-dir=<DIR>` on stdout and runs until it is terminated; a second `run` on a held state directory exits 1 with one `error:` line naming it.
  `--listen <ADDR>` is `127.0.0.1:0` by default, so the operating system chooses the port.
  It installs the log before anything else, and after the store opens it opens the secret backend and sweeps what removed sources left, before it binds the listener.
  `--event-retention <N>`, else `NOETAXIS_EVENT_RETENTION`, else 100000 (`DEFAULT_EVENT_RETENTION`), is how many of the latest events of each workspace the store keeps, and `--event-buffer <N>`, else `NOETAXIS_EVENT_BUFFER`, else 1024, how many events one event stream queues; each must be a positive integer, the flag wins over the variable, and any other value stops `run` before it starts, a flag value as a usage error with status 2 and a variable with one `error:` line and status 1.
  `--log-level <error|warn|info|debug|trace>`, else `NOETAXIS_LOG_LEVEL`, else `warn`, is the least severe log record written, `trace` the most verbose; `--secret-backend <keychain|file>`, else `NOETAXIS_SECRET_BACKEND`, else `keychain` on macOS and `file` elsewhere, is where the source passwords the daemon is given are stored, and `keychain` on another platform stops `run` with one `error:` line.
  Both follow the same rules as the two settings above, and `noetaxisd run --help` documents them and the log record.
  The readiness line and the control answers on stdout are unchanged by the log.
  While it runs it reads control lines on stdin (`workspace create <NAME>`, `workspace rename <ID> <NAME>`, `session create <WORKSPACE_ID>`, `session close <ID>`) and answers each on stdout once the store committed it, raising the advanced signal of the service; the end of stdin does not stop it.
  `state-dir` prints the resolved state directory without creating it; `workspace create|list|rename|show`, `session create|list|close` and `backup <DEST>` work on the store, also beside a running daemon, without taking its lock; every failure is one `error:` line on stderr with exit status 1.
  `--help` and `--version` (`noetaxisd 0.1.0`) print on stdout with exit status 0, a bare run prints the help and starts nothing, and an unknown flag is a usage error on stderr with exit status 2.
  It has no signal handling yet.

Rules for the daemon:

- No connector call in an `async fn` body and no `block_on` anywhere in `src/`: connector work, the `CancelHandle` included, runs on a blocking thread.
- The connection and its stream never leave the blocking closure that opened them.
- No Tokio, session, network or daemon type or concern moves into `noetaxis-core`; the core's manifest does not change for the daemon.
- The store is synchronous `std` and `rusqlite` code; an async caller reaches it from a blocking thread.
- Every state transition is one write that records exactly one event in the same transaction; a write that changes nothing records no event, and a keyed one stores only its idempotency key.
- An idempotency key is written in the same transaction as its change and its event, never apart from them.
- An event reaches a stream only by being read from the committed store: the service raises the advanced signal after a commit, never before, and the signal carries no event.
- A released migration step is never edited: a schema change is a new step with the next version.
- No public operation creates a record under a caller-chosen ID, and no ledger row is ever deleted.
- The words axum, hyper and tungstenite appear only under `src/transport.rs` and `src/transport/`; the service and the store know no HTTP or WebSocket type, and the transport calls the service.
- The listener binds only a loopback address, and every request and upgrade passes the local token check before any route runs.
- The local token is never printed: it reaches no stdout, stderr, log line, event, error or response, and the token file is the only place it is written.
- A source's password is never written to the store, its WAL, a backup, an event, a log line, a response or an error: it is split off before any of them sees it, the store keeps a `SecretRef`, and only the secret backend, a referenced variable or a referenced file holds the value ([ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md)).
- Only `run` installs the log, every log line passes the redactor, and nothing logs a secret on purpose; stdout keeps only the readiness line and the control answers.

Its execution tests run every query through `ExecutionHost` and the router, never a connector directly, inside `#[tokio::test(flavor = "multi_thread")]`, and read states from the execution rather than from elapsed time.
`tests/execution.rs` covers SQLite and DuckDB: a query run to completion with its rows, a result streamed in more than one batch with its total rows, a cancel between batches and one inside the engine with a later query on the same host, the daemon limit and the source limit with their queued state, a cancel while queued that never opens its source, a write refused with `Error::ReadOnly` that releases its slots, routing errors, a dropped execution that frees its slot and a failed connection that never shows the credential; its scratch files live under `CARGO_TARGET_TMPDIR`, and it reads the core's fixtures without writing them.
`tests/postgres.rs` covers the same run, stream and cancel behaviors and the password on the PostgreSQL fixture, under [the fixture rule](#the-postgresql-fixture), through the core's support module, which it includes by `#[path]` and resolves on a plain thread because that module loads the fixture on a runtime of its own; `tokio-postgres` is a dev-dependency for that module only.
`tests/state_dir.rs` covers the selection by flag, variable and platform default as the pure function it is, the flag winning over the variable, empty values, the macOS and Linux defaults, the default without `HOME`, owner-only modes and the exclusive lock.
`tests/store_migrations.rs` covers every migration step applied and recorded on a fresh database, none on a reopen, an older database migrated forward, the store at version 3 with `idempotency_keys` added by step 2 and `sources` by step 3, version 1 and version 2 stores with data migrated to the current version intact, the `sources` table belonging to workspaces with unique names and known kinds, the table set, the `queries` execution state, WAL mode with `synchronous=FULL` and the other settings, the file modes, and a newer or foreign database refused with its bytes unchanged.
`tests/store.rs` covers workspace, session and block operations and their errors, the ID prefixes, IDs independent of names and state directories, no ID minted again after a record is deleted by hand, block types, lifecycle states and versions, exactly one event per transition, per-workspace sequence numbers across reopens and concurrent writers, and a write failed inside its transaction after its event that leaves neither state nor event.
It also covers the keyed writes: a key sent twice, also after a reopen, that commits once and returns the same response, a key reused for another request, a keyed rename to the same name that stores its key without an event, a failed keyed write and one failed before its commit that store no key; snapshots taken while a writer commits, exact `events_after` ranges, and retention with its too-old cursor.
It covers the sources too: registered, listed, shown and removed with one event each, a taken or empty name and an unknown workspace or source refused, a discovery recording one event and leaving the source as it is, the next sequence number for every source transition, a keyed source write sent twice committing once, a failed source write leaving no row, event or key, and a snapshot listing the sources as of its sequence number.
`tests/store_wal.rs` holds the WAL validation tests that ADR 0017's "Results" names: a long reader during an event burst, the WAL bound after a long burst, abandoned and failed transactions, a write transaction cut off by SIGKILL of a second process (this test binary started again) while its uncommitted frames are in the WAL, and a backup under concurrent writes restored in a fresh state directory.
`tests/noetaxisd.rs` spawns the built binary (`env!("CARGO_BIN_EXE_noetaxisd")`) for the help, the version, the bare run, the unknown flag and `state-dir` with the flag, the variable and the platform default, with `HOME` pointed into scratch.
`tests/process.rs` runs `noetaxisd run` as real processes on real state directories, waiting on the readiness line and on each acknowledgment, never on a fixed sleep: readiness after migration and lock, with the readiness line parsed for its loopback address, commits that survive SIGKILL of the daemon that made them and a restart, a second daemon refused, a newer store refused with its bytes unchanged, owner-only files under umask 000, the address and token files included, the workspace and session commands across processes and beside a daemon, and an online backup taken while the daemon commits and restored under a new daemon.
`tests/protocol.rs` and `tests/events.rs` test session protocol version 1 against a real `noetaxisd run` over real sockets through the harness `tests/daemon_support/mod.rs`, which starts the daemon with `--listen 127.0.0.1:0` on its own state directory, waits for its readiness line with a generous deadline, parses the address from it, reads the token file, and talks to it over one hyper HTTP/1.1 connection per client and a WebSocket handshake; the settings of `run` are removed from the inherited environment, so only a test sets them.
`tests/protocol.rs` covers the readiness address that accepts protocol connections, version negotiation chosen and refused with the supported versions, requests and upgrades refused without a valid local token and accepted with it, workspaces and sessions made over the protocol matching `noetaxisd workspace show`, attach and detach leaving every session and event unchanged even when a connection drops, an idempotency key retried on the same connection, on a new connection and after a daemon restart, a mutating request without a key, a key reused for another request, snapshots with their sequence number, a non-loopback `--listen` refused before the state directory is touched, and the token in no output and no response body ([ADR 0019](docs/decisions/0019-local-transport-and-local-authentication.md), "Evidence").
`tests/events.rs` covers the event stream: upgrades refused without a valid token, refused subscriptions with their structured answer and close, replay from a cursor and live events after the latest cursor, snapshot then follow under four concurrent writers receiving every later event once in order, a cursor older than `--event-retention` told to resnapshot, a client that stops reading disconnected as `slow_consumer` under `NOETAXIS_EVENT_BUFFER` while another keeps up, a reading client replaying a backlog longer than the buffer under a concurrent writer reaching live events without a close, every streamed event already in the store with commits of the administrative commands beside the daemon reaching the stream, invalid retention and buffer settings refused, and, in process, a write failed before its commit sending no event ([ADR 0020](docs/decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md), "Evidence").
`tests/sources.rs` covers the source registry over the protocol on the committed fixtures, read in place with their bytes unchanged: each local kind (a SQLite file, a DuckDB file, a directory of CSV files, a Parquet file and a JSON file) registered with a `src_` ID and one `source.registered` event on the stream and in replay, refused registrations (a missing file or directory, a relative path, an unsupported kind, a taken name, an unreachable PostgreSQL URL with and without a password, an unknown workspace and a missing key) leaving no source, event or secret and nothing on stderr, a retried registration key, listing, showing and removal with its event and its graph file, the snapshot's sources, discovery of a CSV directory and a SQLite file into one graph each, once per key and unchanged after a restart, the local token required by every source route, a discovery whose source vanished recording nothing, and the startup sweep of the graph files and stored secrets of removed sources ([ADR 0022](docs/decisions/0022-workspace-graph-location.md), "Evidence").
`tests/sources_postgres.rs` covers PostgreSQL sources on the fixture under [the fixture rule](#the-postgresql-fixture): registration by `env` reference with its event, refusals of a source without a password it can read, an inline password in the URL's user information and in its `password` parameter moved to the file backend with the raw bytes of the store and its sidecars holding no form of it, the marker test at the default and at the most verbose log level over the store, its sidecars, the graph files, every event, stdout and stderr, the backup file and every protocol message both ways, and discovery of the `ledger` schema beside a CSV source once per key and again after a restart without the password ([ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md), "Evidence").
It records every protocol message with `tests/daemon_support/capture.rs`.
`tests/logging.rs` parses every stderr line of a real daemon at `trace` as the documented record without the token, checks that the default level leaves a quiet run's stderr empty, the variable and the flag of the level, the owner-only `secrets` directory, wrong values of both settings, the Keychain backend by platform and the help of `run`.
`tests/secret_file.rs` covers the file backend and file references in process: owner-only items read back and deleted, never overwritten, refused once no longer owner-only, invalid item IDs and other backends' references refused, and a referenced file read without its final line ending and refused when it is open to others, not regular, relative or empty.
`tests/secret_keychain.rs` stores, reads back and deletes an item of the real macOS Keychain; it compiles on macOS only and is ignored in the default run, so no default test touches an OS keyring, and it runs locally with `cargo test -p noetaxis-daemon --test secret_keychain -- --ignored`, never in CI.
The harness starts every daemon with `NOETAXIS_SECRET_BACKEND=file`.
A doc test in `src/execution.rs` shows `Limits::new(0, 1)` does not compile.
Every daemon test keeps its scratch files under `CARGO_TARGET_TMPDIR`.
The state directory, store, WAL, process, protocol, event, source, logging and secret tests take each scratch path from `tests/scratch_support/mod.rs`, which names it after the test, the process ID, the time and a counter, never removes a path another run could use, and removes its own path when the test passes, and every daemon they start listens on a port the operating system chose, so several runs of the daemon tests can run at once.

### `crates/noetaxis-protocol`

The wire contract of the session protocol between `noetaxisd` and its clients, and nothing else: serde types and pure functions, with no runtime, transport, server or store ([ADR 0016](docs/decisions/0016-daemon-crate-boundary-and-process-model.md), [ADR 0019](docs/decisions/0019-local-transport-and-local-authentication.md), [ADR 0020](docs/decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md)).
It depends only on `serde`, `serde_json` and `thiserror` through the workspace pins, and on no other member, so neither `noetaxis-daemon` nor `noetaxis-core`, nor `tokio`, `axum`, `hyper` or `rusqlite`, is in its dependency tree.
[docs/protocol/v1.md](docs/protocol/v1.md) documents version 1 with JSON examples, and [docs/protocol/README.md](docs/protocol/README.md) indexes the versions and states the compatibility rules.

- `version` - `PROTOCOL_VERSION` (1), `SUPPORTED_VERSIONS`, the negotiation request and response, and `negotiate`, which chooses the highest version both sides speak or refuses with `unsupported_version` and the supported versions.
- `error` - the structured `ErrorBody` and its stable `ErrorCode` (`unauthenticated`, `unsupported_version`, `invalid_request`, `missing_idempotency_key`, `idempotency_key_reused`, `unknown_workspace`, `unknown_session`, `session_closed`, `resnapshot_required`, `not_found`, `unknown_source`, `source_name_taken`, `unsupported_source_kind`, `source_unavailable`, `secret_unavailable`, `discovery_failed`, `internal`), each with its HTTP status; a code it does not know is kept as `ErrorCode::Unknown`.
- `message` - the workspace, session, block, source, source graph and snapshot records, the source credential of a registration and the credential reference of a source, which names no secret, the request and response bodies of every HTTP operation, and the validated `IdempotencyKey`, 1 to 128 printable ASCII characters.
- `event` - the `Event` envelope with its `EventType`, an unknown type parsing as `EventType::Unknown`, the `ClientMessage` and `ServerMessage` of the event stream, unknown types parsing as their `Unknown` variant, and the `DisconnectReason` close codes: 4000 `slow_consumer`, 4001 `resnapshot_required`, 4002 `unsupported_version`, 4003 `unknown_workspace`, 4004 `invalid_request`, 1001 `going_away` and 1011 `internal`.
- `local` - the local discovery contract: the file names `listen-address` and `local-token`, the `authorization` and `idempotency-key` headers, the `Bearer` scheme and every path of version 1.

Rules for the protocol crate:

- It never depends on a runtime, transport, server or store crate, or on another member; a type the daemon needs internally stays in the daemon.
- Every record and body ignores unknown fields, and a reader skips event and stream message types it does not know; a change that a reader of the same version cannot ignore or skip is a new version with its own document under `docs/protocol/`.
- Every JSON block of `docs/protocol/` follows a marker naming its protocol type, and a change of a type changes its examples in the same commit.

Its unit tests sit beside each module: codes, event types and close codes that round-trip and stay distinct, unknown fields ignored, unknown codes, event types and stream messages kept or skipped, negotiation, idempotency key validation and the paths.
`tests/doc_examples.rs` reads every document under `docs/protocol/` at test time and parses every marked JSON example as its type, checking that it serializes back to the same JSON value unless its marker ends in `, unknown fields`; it fails on an unmarked block, an unknown type, an example that does not parse or round-trip, a document without examples other than the index, and a type no document shows.

### Code rules

- No panic on a production path.
  All four crates deny `clippy::unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented` and `unreachable` outside tests, at the root of every library and binary target; return a structured `Error` instead.
- No warning suppression: no `#[allow]` or `#[expect]`, no `RUSTFLAGS`, and no lint relaxation in a `clippy.toml` or `.cargo/config.toml`.
  Fix the cause of a warning.
- No `unsafe`.
- No credential in an error message or in output: errors carry a location or a source name, never a connection string, a `Secret` or the daemon's local token.

### The SQLite fixture

- `crates/noetaxis-core/tests/fixtures/sample.sql` and `sample.db` are committed together.
  Edit `sample.sql`, then, in that directory, delete `sample.db` and regenerate it with `sqlite3 sample.db < sample.sql`.
  A test rebuilds a database from `sample.sql` and compares it with `sample.db`, so editing one without the other fails.
- The fixture stays in the default rollback-journal mode; never switch it to WAL.
- Tests never write the fixture.
  They open it read-only, assert that its bytes are unchanged, and write scratch files only under `CARGO_TARGET_TMPDIR`.
- A schema change is mirrored in `expected()` in `crates/noetaxis-core/tests/sqlite.rs` and in `EXPECTED` in `crates/noetaxis-cli/tests/schema.rs`, and in the profiles and relationships that `crates/noetaxis-core/tests/sqlite_profile.rs`, `tests/sqlite_relationships.rs` and the CLI's `tests/sources_intelligence.rs` expect of it, such as its three single-column foreign keys and the composite one of `Shipments`.

### The DuckDB database fixture

- `crates/noetaxis-core/tests/fixtures/warehouse.duckdb` was written once by the bundled DuckDB engine; the SQL that produced it, its relations and their types are in `crates/noetaxis-core/tests/fixtures/README.md`.
  No `duckdb` CLI is needed or assumed: to change it, edit that SQL and run it the same way through the `duckdb` crate, then update the expected values in the core's `tests/duckdb.rs`, `tests/duckdb_containment.rs` and `tests/duckdb_profile.rs` and in the CLI's `tests/routing.rs`, `tests/sources_schema.rs`, `tests/sources_query.rs` and `tests/sources_intelligence.rs`.
- Tests never write it: they open it read-only, in place or as a scratch copy, and compare its bytes and its directory listing before and after, so a sidecar such as a `.wal` file is noticed.

### The PostgreSQL fixture

The `postgres` feature tests run against a real server: the pinned image `postgres:18.7`, started by `scripts/postgres-fixture.sh` with Docker.
The host needs only Docker and bash.

- Start it with `bash scripts/postgres-fixture.sh start`.
  It starts, or reuses, the container `noetaxis-postgres-fixture`, published on `127.0.0.1:54329` only, so it works while another server holds 5432.
  It generates a test certificate authority and server certificate inside the container, turns TLS on, and copies the authority to `target/postgres-fixture/ca.crt`; no certificate or key is committed.
- Then export the two variables that `bash scripts/postgres-fixture.sh env` prints, in this checkout:

  ```sh
  export NOETAXIS_TEST_POSTGRES_URL=postgres://postgres:noetaxis-fixture-password@localhost:54329/noetaxis_test
  export NOETAXIS_TEST_POSTGRES_CA=<repository>/target/postgres-fixture/ca.crt
  ```

  The second line holds the absolute path of this checkout; `eval "$(bash scripts/postgres-fixture.sh env)"` sets both.
- Or do both in one step, which also suits a command that cannot `eval`: `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-core --no-default-features --features postgres`.
  `run` starts or reuses the server, then runs the command with both variables exported; it can run again against the same server.
- To run the CLI by hand against the fixture, append the certificate authority to the URL, because `sslmode` defaults to `verify-full` and the test authority is not a public root:

  ```sh
  bash scripts/postgres-fixture.sh run sh -c 'target/debug/noetaxis schema "$NOETAXIS_TEST_POSTGRES_URL?sslrootcert=$NOETAXIS_TEST_POSTGRES_CA"'
  ```

- Set `NOETAXIS_PG_PORT` for another host port, for `start`, `env` and `run` alike.
  A container already publishing another port is refused with a message, not reconfigured.
- With `NOETAXIS_TEST_POSTGRES_URL` unset, each PostgreSQL test returns without testing anything and the test binary prints a notice naming the variable, so a plain `cargo test` passes on a machine without Docker.
  With `CI` set to a non-empty value, as on GitHub Actions, the same tests fail instead, naming the variable, so CI can never pass by skipping.
  With the URL set, a missing `NOETAXIS_TEST_POSTGRES_CA` always fails.
- Stop and remove the server with `bash scripts/postgres-fixture.sh stop`.
  The script only ever starts, reuses or removes the container it created, recognized by its name and the label `noetaxis.fixture=1`; a container with that name but without the label is left alone and reported.
- The fixture data is `crates/noetaxis-core/tests/fixtures/postgres.sql`.
  The tests load it themselves before the first test uses the server (`tests/postgres_support/mod.rs`): under a PostgreSQL advisory lock, in one transaction, and only when a content marker stored on the server differs from the file, so an edit is picked up by the next run.
  The fixtures README describes its relations and how to load it by hand.
- The schema `ledger` holds the cases of the intelligence tests (`tests/postgres_profile.rs`, `tests/postgres_relationships.rs` and the CLI's `profile` and `discover` tests): `ledger.transfers.payer` declares the foreign key `transfers_payer_fkey` to `ledger.accounts.id` under a name that shares no token with its target, `ledger.statements.account_id` references `ledger.accounts.id` by name and value with no constraint, and `ledger.payroll` is the one table on which `noetaxis_reader` has no privilege, granted table by table and without default privileges.
  Its table names occur in no other schema, since relationship keys name tables by their bare name; keep it that way when adding a table.
- The CLI's PostgreSQL tests (`crates/noetaxis-cli/tests/postgres.rs`) and the daemon's (`crates/noetaxis-daemon/tests/postgres.rs` and `tests/sources_postgres.rs`) use the same server, variables and rule, so `cargo test --workspace` and `cargo test -p noetaxis-daemon` skip them locally without the URL and fail under `CI` without it.
- The CI `rust` job runs the same image as a service container and runs `bash scripts/postgres-fixture.sh enable-tls <container>` on it after checkout, then the workspace `Test` step and the `--features postgres` test step with both variables set.

### Verification

Run these after any change under `crates/` or to the root `Cargo.toml`:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
cargo test -p noetaxis-daemon
cargo clippy -p noetaxis-core --no-default-features --all-targets -- -D warnings
cargo test -p noetaxis-core --no-default-features
cargo clippy -p noetaxis-core --no-default-features --features sqlite --all-targets -- -D warnings
cargo test -p noetaxis-core --no-default-features --features sqlite
cargo clippy -p noetaxis-core --no-default-features --features duckdb --all-targets -- -D warnings
cargo test -p noetaxis-core --no-default-features --features duckdb
cargo clippy -p noetaxis-core --no-default-features --features postgres --all-targets -- -D warnings
cargo test -p noetaxis-core --no-default-features --features postgres
cargo clippy -p noetaxis-core --no-default-features --features graph-store --all-targets -- -D warnings
cargo test -p noetaxis-core --no-default-features --features graph-store
```

`cargo clippy --all-targets` and `cargo test --workspace` build every member, the daemon and the protocol crate included, and the core with all four features, `sqlite`, `duckdb`, `postgres` and `graph-store`, because the CLI and the daemon enable them, so they prove no connector and not the graph store on its own.
`cargo test -p noetaxis-daemon` is the daemon's test command, and the one [ADR 0016](docs/decisions/0016-daemon-crate-boundary-and-process-model.md) names: the daemon has no features of its own and enables the core's `sqlite`, `duckdb`, `postgres` and `graph-store` features unconditionally, the same four as the CLI since [ADR 0022](docs/decisions/0022-workspace-graph-location.md), so this command builds the core with the same features as the workspace commands and runs only the daemon's tests, the ones the workspace commands also run; it no longer shows a build the workspace commands cannot.
It runs the execution host tests, the state directory, migration, store and WAL tests (`tests/state_dir.rs`, `tests/store_migrations.rs`, `tests/store.rs`, `tests/store_wal.rs`), the process tests of the real `noetaxisd` (`tests/noetaxisd.rs`, `tests/process.rs`), the protocol and event stream tests against it over real sockets (`tests/protocol.rs`, `tests/events.rs`), and the source registry, logging and secret tests (`tests/sources.rs`, `tests/sources_postgres.rs`, `tests/logging.rs`, `tests/secret_file.rs`), described under [`crates/noetaxis-daemon`](#cratesnoetaxis-daemon); [ADR 0017](docs/decisions/0017-workspace-store-and-state-directory.md), "Results", [ADR 0018](docs/decisions/0018-identity-format-and-event-sequence.md), [ADR 0019](docs/decisions/0019-local-transport-and-local-authentication.md), [ADR 0020](docs/decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md), [ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md) and [ADR 0022](docs/decisions/0022-workspace-graph-location.md), "Evidence", name the tests behind each store, identity, transport, event stream, credential and graph property.
Every daemon it starts uses the file secret backend, so the whole command touches no OS keyring and passes on a host without a secret service.
The Keychain backend's test is ignored by it; run it on macOS after any change to `src/secret/keychain.rs` with `cargo test -p noetaxis-daemon --test secret_keychain -- --ignored`, which stores, reads and deletes one test item of the user's Keychain; CI does not run it.
To run only the protocol tests, `cargo test -p noetaxis-daemon --test protocol --test events`; each test starts its own daemon on its own state directory and port, so several of these runs can go at once.
`cargo test -p noetaxis-protocol` runs the protocol crate's unit tests and `tests/doc_examples.rs`, which parses every example of `docs/protocol/`; `cargo test --workspace` runs them as well.
The CLI's `tests/daemon_client.rs` needs the daemon binary as a sibling: it runs `noetaxisd` from the directory of the `noetaxis` binary under test, since the CLI does not depend on the daemon crate and Cargo builds `noetaxisd` there only when the daemon is a package of the same command.
`cargo test --workspace` builds both, so it runs these tests; `cargo test -p noetaxis-cli` alone does not build `noetaxisd`, so they skip with a notice naming the missing binary, and with `CI` set to a non-empty value they fail instead, as the PostgreSQL tests do.
To run only them, build the daemon first with `cargo build -p noetaxis-daemon`, then run `cargo test -p noetaxis-cli --test daemon_client`.
The same holds for `tests/daemon_source.rs`, run alone with `cargo test -p noetaxis-cli --test daemon_source` after the same build.
The daemon holds no feature `cfg` attribute, only `cfg(test)` on unit test modules and `cfg(target_os = "macos")` on the Keychain backend and its test, so the workspace `cargo clippy --all-targets` lints every line of it on macOS, and no daemon-only lint command is needed; on Linux, CI included, it does not compile the Keychain backend and lints the other branch of `secret::open` instead, so run the workspace lint on macOS after changing either.
The fifth and sixth commands prove the core, the router, the intelligence engine and the graph model included, without any engine: the sixth runs the intelligence unit tests on a stub `Connection`, the statements of every dialect, the row budget and the observations among them, and the unit tests of `graph::model`, `graph::record`, `graph::traverse`, `graph::datactx` and `graph::portable`, and the build would fail if the intelligence or graph code named a feature-gated module.
The `sqlite`, `duckdb` and `postgres` pairs prove each connector with only its own feature, and the intelligence engine natively on it: `tests/sqlite_profile.rs` and `tests/sqlite_relationships.rs` with `sqlite`, `tests/duckdb_profile.rs` and `tests/duckdb_metric.rs` with `duckdb`, and `tests/postgres_profile.rs`, `tests/postgres_relationships.rs` and `tests/postgres_redaction.rs` with `postgres`.
The last two prove the graph store with only its own feature, no connector and no DuckDB compiled: the unit tests of `graph::store` and `tests/graph_store.rs`, which builds every snapshot by hand and covers the single decision path that writes `approved`, revisions that stay readable, decided relationships kept across runs, conflicts and the stale marker, migration of a version 1 file and of a version 2 file the test builds (`migrates_a_version_2_file_and_keeps_content`, which also checks the rebuilt decisions table and a decision without facts), a newer version refused with the file unchanged, a failed and an abandoned write that leave the last committed state, WAL mode, the `.datactx` refusal, unknown and ambiguous decision keys, stable identifiers and the source binding, glossary terms with status `generated`, and a database that is not a graph file.
The same two commands run `tests/graph_datactx.rs`, the `.datactx` import on folders it writes by hand in the shape the oracle writes for `evals/dataset-hard`: the status of each kind, verdicts as decisions through the single approval path with an accepted key present and a rejected key absent from relationships.json, `approved` only in the decisions table, the committed `evals/glossary-hard.json` as 12 generated terms, a glossary without `generatedAt`, a second import that appends a revision, an import whose last step fails leaving the graph unchanged, and approval claims outside verdicts.json refused.
They also run `tests/graph_portable.rs`, the portable form: a graph with an imported folder, two revisions, conflicts, two decisions on one key and items that round-trips to the same bytes and the same graph, an empty graph that round-trips, an import into a graph that holds anything refused unchanged, a document claiming `approved` outside the decision history refused, and a failing write that leaves the graph empty.
The graph tests that also need a connector run only in `cargo test --workspace`: `tests/graph_discovery.rs` (`duckdb` and `graph-store`) records CSV files that change between runs for the `endpoint-missing` and `overlap-below-floor` conflicts and three readable revisions, checks on `evals/dataset-hard` that the model the graph holds after one accepted and one rejected relationship equals what `apply_verdicts` and `build_semantic_model` give, and asserts the traversal of a table and of a glossary term field by field; `tests/graph_sqlite.rs` (`sqlite` and `graph-store`) records the SQLite fixture, read-only with its bytes unchanged, and checks every status.
The CLI's `tests/graph_import.rs`, described under [`crates/noetaxis-cli`](#cratesnoetaxis-cli), also runs only in `cargo test --workspace`, as every CLI test does.
`cargo test --workspace`, the daemon test command and the `--features postgres` test command test PostgreSQL only with the fixture server's variables set (see [The PostgreSQL fixture](#the-postgresql-fixture)); run them as `bash scripts/postgres-fixture.sh run cargo test --workspace`, `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon` and `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-core --no-default-features --features postgres`.
The first of these runs the credential test of the graph artifacts, `graph_artifacts_of_a_postgres_source_never_hold_the_password` in `crates/noetaxis-cli/tests/postgres.rs`, described under [`crates/noetaxis-cli`](#cratesnoetaxis-cli); like every PostgreSQL test, it fails instead of skipping when `CI` is set without `NOETAXIS_TEST_POSTGRES_URL`.
The first two run the daemon's `tests/sources_postgres.rs`, the inline password and marker tests that [ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md), "Evidence", names among them, under the same rule.

`.github/workflows/ci.yml` has four jobs, each with its own timeout.
The `rust` job runs the commands above except the two duckdb-only ones and `cargo test -p noetaxis-daemon`, after one more step that enables TLS on its PostgreSQL service container; its workspace `Test` step, `cargo test --workspace` with both fixture variables set, runs the credential test, the Rust engine evaluation of `crates/noetaxis-cli/tests/eval.rs` and every other CLI test, `tests/daemon_client.rs` and `tests/daemon_source.rs` against the `noetaxisd` the same step builds included.
Its workspace `Lint` and `Test` steps also lint the daemon and the protocol crate and run every test of both, the store, WAL, `noetaxisd` process, protocol, event stream, source registry (`tests/sources.rs`), logging (`tests/logging.rs`) and file secret backend (`tests/secret_file.rs`) tests and the protocol document examples included, and the daemon's PostgreSQL tests, `tests/postgres.rs` and `tests/sources_postgres.rs`, against the service container; the daemon enables the same core features as the CLI, so `cargo test -p noetaxis-daemon` would build the same core and run the same tests again, and the daemon and the protocol crate add no job and no step, and no DuckDB compile ([ADR 0016](docs/decisions/0016-daemon-crate-boundary-and-process-model.md), "CI"; [ADR 0022](docs/decisions/0022-workspace-graph-location.md)).
The Keychain test is not run in CI, whose hosts are Linux; the secret backend of every daemon the tests start is the file backend.
The `rust-duckdb-only` job runs the two duckdb-only commands, in parallel with the `rust` job.
The `parity` job runs `npm ci` and `cargo build -p noetaxis-cli` once, then the parity check, the `.datactx` import check and the end-to-end acceptance test below, each with `node` on that binary.
The `verify` job runs the Node checks of the oracle: `npm run check:version`, `npm run lint`, `npm run typecheck`, `npm run build`, `npm run test:cli`, `npm run eval:engine` and `npm run eval:engine:hard`.
Each job that builds the CLI or the `duckdb` feature compiles DuckDB from C++ once: both Rust jobs set `CARGO_BUILD_TARGET`, so that their test steps reuse the DuckDB C++ build of their lint steps, and the `parity` job has one cargo invocation ("Build time" in [ADR 0007](docs/decisions/0007-embedded-duckdb.md)).
`crates/noetaxis-core/tests/duckdb_metric.rs`, which needs the `duckdb` feature, prepares the CSV files of `evals/dataset` with the intelligence engine, compiles metrics with a many-to-one join and with filters, runs each SQL string through the DuckDB connector's `execute`, and checks the rows against values it computes from the CSV text itself; it runs in `cargo test --workspace` and in the duckdb-only test command.
The Rust engine evaluation runs in `cargo test --workspace` through `crates/noetaxis-cli/tests/eval.rs`; to see its report, build the CLI and run it on both datasets:

```sh
cargo build -p noetaxis-cli
target/debug/noetaxis eval engine
target/debug/noetaxis eval engine --dataset evals/dataset-hard --cases-file evals/cases/engine-hard.json --glossary evals/glossary-hard.json
```

Each must end with `engine: 18/18 passed (100.0%)` and `engine: 25/25 passed (100.0%)` and exit 0, as `npm run eval:engine` and `npm run eval:engine:hard` do for the oracle.
CI does not run these two report commands as steps of their own: the tests `the_engine_suite_passes_every_case_on_the_evaluation_dataset` and `the_hard_engine_suite_passes_every_case_with_its_glossary` in `crates/noetaxis-cli/tests/eval.rs` assert the same two results in the workspace `Test` step.
After any change under `crates/` that can change a result, measure both again and update [docs/migration/engine-eval.md](docs/migration/engine-eval.md), which records the counts with the commit measured and the date.

Run the parity check after any change under `crates/` that can change what `noetaxis schema`, `noetaxis query`, `noetaxis profile`, `noetaxis discover` or `noetaxis model` prints for a data file, the intelligence engine included:

```sh
cargo build -p noetaxis-cli && node --import tsx --test test/parity/rust-parity.test.ts
```

It compares what the built `target/debug/noetaxis` reports with what the oracle code in `src/` reports for the same files, live, after the intended differences recorded in the file, which its output lists with their reasons:

- on `fixtures/data/users.csv`, `payments.csv` and `events.csv`, the tables, columns, column types and query results of `schema` and `query`;
- on every data file of `fixtures/data`, `evals/dataset` and `evals/dataset-hard`, each dataset in its own oracle database, the output of `profile` against the oracle's `loadFolder` and `profileTable` (tables, row counts, column counts and every column statistic) and the output of `discover` against its `discoverRelationships` and `relationshipKey` (the relationship keys and, per key, its endpoints, confidence, cardinality and four signals);
- on the same three datasets, the output of `model` against the oracle's `buildSemanticModel` over the oracle's loaded table names, profiles and relationships: entity names and tables in order, synonyms, every dimension (name, column, kind, grain, values), every measure (name, agg, column, grain) and `belongsTo`, `hasMany` and `hasOne`.

The Rust commands get a dataset's files in the order of the oracle's loaded tables, so both sides break ties alike.
The keys `profile` and `discover` print beyond the oracle's shape are checked to hold what every one of these datasets must give, then removed before the comparison: every exactness `exact`, every `sampleSize` `null`, empty `observations`, every relationship of kind `inferred` with the provenance `inference`, and one `observedAt` per run.
It runs offline and needs no PostgreSQL server, but it needs the Node dependencies, so run `npm ci` first.
It sits outside `test/*.test.ts`, so `npm run test:cli` does not run it; the `parity` job in `.github/workflows/ci.yml` runs it after `npm ci` and `cargo build -p noetaxis-cli`.
An intended difference is added to `INTENDED_DIFFERENCES` with its reason, and to the parity row of [`docs/capability-matrix.md`](docs/capability-matrix.md), only when the difference is deliberate; never change the oracle to make the check pass.

Run the `.datactx` import check after any change under `crates/` that can change what `noetaxis graph import-datactx`, `graph show` or `graph export` prints:

```sh
cargo build -p noetaxis-cli && node --import tsx --test test/parity/datactx-import.test.ts
```

For each of `fixtures/data`, `evals/dataset` and `evals/dataset-hard`, it copies the dataset's top-level data files into a new directory under the system's temporary directory, runs the oracle's own `inspect` on the copy as a child process (`node --import tsx src/adapters/cli/index.ts inspect <copy>`), and imports the `.datactx` folder it wrote with the built `target/debug/noetaxis graph import-datactx` into a new graph file.
Every expectation is read at test time from the JSON files the oracle just wrote, never from committed values:

- `graph show` lists exactly the relationships of relationships.json, the same keys and, per key, the same from and to table and column, confidence and cardinality, each `inferred` with no decision, and the entities of semantic-model.json with their name, table and associations, in order;
- in the `graph export` document, every table, column, relationship, entity, dimension and measure node of the revision carries `importedFrom` with the name of the file it came from and that file's `generatedAt`;
- on a second copy of `evals/dataset-hard`, with a verdicts.json written before `inspect` that accepts one key and rejects another, both picked at test time from the oracle's relationships, and the committed `evals/glossary-hard.json` copied unchanged as glossary.json, both keys are `approved` with the matching decision recorded by `import:verdicts.json`, the rejected one although relationships.json no longer lists it, every other relationship stays `inferred`, and the 12 entries are `generated` glossary terms with `source` `finance-glossary.md` and `importedFrom` naming glossary.json;
- a `term-embeddings.json` of arbitrary content, which the import never opens, changes neither the export nor `graph show`;
- the listing and bytes of every copy, data files and `.datactx` alike, are the same before and after each import.

It writes nothing under the repository, removes its temporary directories at the end, and never skips: a missing binary or a failing oracle run fails it.
It needs the Node dependencies, so run `npm ci` first; like the parity check, it sits outside `test/*.test.ts`, and the `parity` job in `.github/workflows/ci.yml` runs it after the parity check, on the binary the same job built.

Run the end-to-end acceptance test after any change under `crates/` that can change what `noetaxis profile`, `discover --graph` or a `graph` command prints or records:

```sh
cargo build -p noetaxis-cli && node --import tsx --test test/parity/acceptance.test.ts
```

`test/parity/acceptance.test.ts` follows the whole Phase 3 scenario on the data files of `evals/dataset-hard`, spawning the built `target/debug/noetaxis` for every step, with every graph file in a new directory under the system's temporary directory:

- `profile` lists one table per data file, named by its file stem;
- `discover --graph` records at least two relationships into a new graph file, and of the keys it printed, the first in sorted order is accepted with `graph accept` and the last rejected with `graph reject`;
- a second `discover --graph` raises the revision `graph show` prints, both decided relationships stay `approved` with the decisions `accepted` and `rejected`, and every other relationship is neither approved nor decided;
- the oracle's own `inspect`, run as a child process on a temporary copy of the data files whose `.datactx` holds a verdicts.json with the same two decisions, writes a folder that `graph import-datactx` imports into a new graph file with the same relationship keys, and the same `status` and `decision` per key, as the discovered graph;
- `graph export` of the discovered graph and of the imported graph, each read with `graph import` into a new graph file, exports the same bytes and prints the same `graph show` bytes as the graph it came from;
- the listing and bytes of `evals/dataset-hard` are the same before and after, with no `.datactx` folder made in it.

No key or relationship is committed in the test: each is read from the binary's output or from the files the oracle just wrote.
It writes nothing under the repository, removes its temporary directory at the end, and never skips: a missing binary or a failing oracle run fails it.
It needs the Node dependencies, so run `npm ci` first; it sits outside `test/*.test.ts`, and the `parity` job in `.github/workflows/ci.yml` runs it after the `.datactx` import check, on the binary the same job built.

## TypeScript layout: core / engine / adapters

- `src/core/` - pure logic with **zero npm dependencies** (discovery, agent loop, sql utils, formatters, types).
  Keep it that way: no Node built-ins beyond types, no fetch, no fs.
- `src/engine/` - `QueryRunner` implementations. `engine/duckdb` binds native `@duckdb/node-api` for files; `engine/attach` attaches external Postgres/MySQL/SQLite read-only and exposes their tables as pushdown views.
  Anything that reaches an external database must stay `READ_ONLY` and must never let a credential into a log line or an artifact (`redactConnectionString`).
- `src/ai/` - provider-agnostic LLM completion (Anthropic / OpenAI, BYOK). Credentials come from env via `adapters/cli/ai-env.ts`.
- `src/embed/` - embedding interface; `@huggingface/transformers` is an **optionalDependency**, loaded only via dynamic import.
- `src/adapters/` - thin, replaceable surfaces: `adapters/cli` and `adapters/mcp` (stdio MCP server).
  Surfaces depend on core/engine, never the reverse.
  `adapters/cli/source.ts` resolves a folder or a `--db` connection into one `Source`, so commands never branch on where the tables came from.
  `core/agent/toolkit.ts` is the **single** definition of the read-only agent tools; the `ask` loop and the MCP server both consume it. Add a tool there, not in a surface.
  `core/agent/loop.ts` runs a self-critique **verification pass** before finalizing (projection/ranking/safety); it is on by default for `ask` (`--no-verify` off) and lives in our loop, not the toolkit, so MCP clients drive their own. `eval:agent --no-verify` measures the pre-verification baseline - keep it as the control when tuning the checklist.
  The MCP SDK is a devDependency on purpose - tsup bundles it (`noExternal`) so the shipped CLI carries none of its HTTP-transport deps. Keep `dependencies` at one entry.

The tsconfig has `lib: ["ES2022"]` with **no DOM** on purpose - browser APIs in
core/engine are a type error, not a code-review catch.

## Artifacts contract

- `inspect` writes `.datactx/` (schema.json, relationships.json,
  semantic-model.yaml/.json, inspect-summary.md; optionally term-embeddings.json).
- There are **two curation layers**, both inputs that every surface must honor and re-runs must preserve:
  - `.datactx/verdicts.json` - which joins are real (reject/override inferred joins).
  - `.datactx/glossary.json` - what things mean (descriptions + synonyms from `enrich`).
    `prepareDataset` re-applies it over the freshly derived model, the same way verdicts are
    re-applied over freshly inferred relationships. A glossary entry may name a column that
    became a **measure** rather than a dimension (numeric columns always do), and measure/dimension
    synonyms are indexed by `buildTermCatalog` - that chain is the only route from a business word
    like "revenue" to an opaque column like `amt_c`, so do not break a link in it.

## Evals

- `evals/dataset/` is a committed trap dataset; `evals/cases/*.json` are the graded cases.
  Both are inputs - never regenerate them to make a run pass.
- `npm run eval:engine` is deterministic and gates CI. `npm run eval:agent` costs tokens and is manual.
  The Rust port of the engine suite, `noetaxis eval engine`, grades the same case files with the same rules; see [Verification](#verification).
- A failing case is either a real defect or a wrong case. **Do not tune the engine to turn a case green** -
  fix the defect or fix the case, and say which.
- Agent grading is value-based (`src/evals/grade.ts`): column names and row order are ignored unless
  the case sets `orderSensitive`. Add behavioral expectations (`mustUseTool`, `maxSteps`) when the
  *route* to the answer matters, not just the number.
- Tool **subsetting** belongs in `createDataToolkit` (`only`), not in a surface - same rule as adding
  a tool. A surface that built its own tool list would be a second place that knows tool names.

### The grounding A/B (`eval agent --ab`, `src/evals/arms.ts`)

`grounded` vs `raw-sql` measures the product's central claim, so its integrity rules are strict:

- **`grounded` is the zero-override arm** - no `tools`, no `systemPrompt`, so it runs the shipped
  path. A test asserts it is identical to a plain `runAgentSuite()`; keep it that way or "we measured
  what ships" stops being true.
- **The control's prompt is a mechanical translation of `AGENT_SYSTEM_PROMPT`.** Licensed edits: name
  the read-only statements it inspects with (it has no `describe_table`), and drop the "ground your
  SQL in the relationships below" line. No dataset knowledge, no added strategy hints, and keep
  "All tools are read-only" - that is mechanics parity, and dropping it would break the safety case
  for a reason unrelated to the hypothesis.
- **A/B grading is accuracy-only for both arms** (`behavioral: false`). Leaving the case file's
  assertions on would grade the grounded arm on correctness *and* efficiency while grading the
  control on correctness alone - a strictly harder rubric for the arm under test. Behavioral
  assertions stay live in the single-arm `eval:agent` regression run, which is where they belong.
- **Identical `maxSteps`, `verify`, model and temperature in both arms.** A run is invalid - not a
  result - if either arm hit the turn budget (`budgetExhausted`) or if the control failed a
  `baseline` control case. Read those validity checks before reading the score.
- **Never quote an A/B number without its `config` block.** Reports carry the arm, repeat, verify,
  behavioral, maxSteps, tools and the exact system prompt for exactly this reason.
- `--repeat` with the strict all-runs-must-pass rule estimates p^N, not p, so the A/B headline is the
  **run-level** pass rate (`runsPassed`/`runsTotal`). With 12 cases the paired per-case table is the
  real evidence; an aggregate delta under roughly 15 points is underpowered, and saying so is the
  honest report.

## Release and verification

- Keep `package.json`, `package-lock.json`, and the latest `CHANGELOG.md` release version in sync.
- Run `npm run check` after code/config changes (version metadata + lint + typecheck + build).
- Run `npm run test:cli` when discovery/CLI logic changes (unit + spawn-based e2e).
- Do not commit demo video artifacts or `.datactx/` inspection output.
- `npm publish` stays deferred and `private: true` stays: the npm package is the legacy TypeScript CLI, and how Noetaxis is distributed is decided in `ROADMAP.md`.
