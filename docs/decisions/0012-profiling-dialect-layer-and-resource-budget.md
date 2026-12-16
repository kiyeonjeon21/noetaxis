# ADR 0012: Profiling dialect layer, row budget, observations and declared relationships

Status: Accepted (2026-12-16)

## Context

The first two milestones of Phase 3 ported the oracle's deterministic intelligence into the module `noetaxis_core::intelligence` ([ADR 0010](0010-intelligence-engine-boundary.md), [ADR 0011](0011-semantic-layer-and-engine-evaluation.md)).
Profiling and relationship discovery were written against the `Connection` trait, but their statements were those of the oracle, written for DuckDB, and the only tested target was embedded DuckDB over CSV files.
The third milestone makes the same engine run natively on SQLite and PostgreSQL as well as on DuckDB.

On the binary of the second milestone, `profile` failed on both other engines:

- On the SQLite fixture `sample.db`, the top-value statement `CAST(... AS VARCHAR)` of the BLOB column `Products.thumbnail` gives text that is not valid UTF-8, which the connector refuses (`cannot convert column value: found TEXT that is not valid UTF-8`).
  SQLite also types values, not columns, so the result schema of `SELECT * FROM <table> LIMIT 0` types every column that is not declared with a fractional numeric type as `Null`, and every such column would get the kind `other`.
- On the PostgreSQL fixture, `AVG` of an integer column is a `numeric`, which the connector maps to `Utf8` when it has no type modifier ([ADR 0009](0009-postgresql-connector.md)), so the statistics reader failed with `cannot convert column avg_value: expected a number, found the Arrow type Utf8`.

[master-prompt.md](../master-prompt.md) sections 6.1 to 6.3 also ask the engine to handle partial metadata and insufficient permissions gracefully, to support sampling, to respect resource budgets and not to perform expensive full-table scans automatically, to use declared database constraints, to store cardinality, evidence, confidence, provenance and observation timestamps, and to distinguish declared from inferred relationships.
Section 6.3 treats cross-source value matching as an explicitly controlled operation, and the roadmap gives federation to Phase 8.

This record answers seven questions:

1. Who owns the SQL dialect of a profiling statement.
2. How much of a table profiling reads, and how each engine samples a larger one.
3. What a statistic says about how it was obtained.
4. Which errors become observations and which still end the run.
5. How foreign keys a source declares relate to the edges inference finds.
6. What a discovery request over more than one source does.
7. What the `profile` and `discover` documents and flags add, and whether CI changes.

## Alternatives

### Dialect ownership

#### Statements built by each connector

Each connector would expose methods that return the profiling statements, or run them, in its own SQL.
The statements would then live in three feature-gated modules, and `cargo test -p noetaxis-core --no-default-features` could no longer test them on a stub connection.
Every connector would also have to know the statement set of the intelligence engine, which is the reverse of the dependency direction ADR 0010 fixes.
Rejected.

#### The dialect derived from the source kind

The intelligence module would choose the SQL from the `SourceKind` of the source.
`Connection` does not expose the source kind, a connection implemented outside the core, such as a test's recording wrapper, has none, and the kind says which connector was configured, not which SQL the connection accepts.
Rejected.

#### One common SQL subset for every engine

The statements would avoid every construct whose spelling or result type differs.
No such subset exists for the failures above: the average needs a cast to a floating type on PostgreSQL, a BLOB needs `hex()` on SQLite, and a column's type is only known from a value on SQLite.
Rejected.

#### The connection names its dialect, and the intelligence module writes the statements

This is the chosen option.

### Reading a large table

#### Always the whole table

This is the behavior of the first two milestones and of the oracle.
It makes every profile exact, but a statement on a table of hundreds of millions of rows scans it whole, once per column, which master-prompt.md section 6.2 rules out.
Rejected as the only mode; it stays the mode of every table within the budget.

#### `LIMIT` for every engine

A derived table of the first rows is portable, but it reads the rows in the engine's physical order, which can be sorted by time or by key.
Kept only where no native sampling is used: SQLite, the generic dialect, and PostgreSQL without a row estimate.

#### Native sampling where an executed test verifies it

PostgreSQL's `TABLESAMPLE BERNOULLI(percent) REPEATABLE(seed)` and DuckDB's `USING SAMPLE reservoir(rows ROWS) REPEATABLE (seed)` both run on the engines this repository pins.
PostgreSQL's `SYSTEM_ROWS` method, which would draw an exact number of rows, is not installed on the fixture server: it fails with SQLSTATE 42704.
This is the chosen option, with `LIMIT` where no native method applies.

#### Statistics scaled up from the sample

The null count, distinct count and top-value counts of a sample would be extrapolated to the table.
Extrapolating a distinct count needs an estimator that the oracle has no counterpart for, and a scaled number is no longer one the engine counted.
Rejected: a sampled statistic describes the sample, unscaled, and says so.

### Failures that do not end the run

#### Every error ends the run

This is ADR 0010's rule.
On a real database, one table the role may not read, or one column whose type the engine cannot compare, would fail the whole profile of a source whose other tables are readable.
Rejected for those two cases.

#### Every error becomes a zero or a `null`

This is the oracle's behavior, which ADR 0010 already rejected, because a printed statistic would no longer be trustworthy.
Rejected.

#### A fixed set of errors becomes an observation, and every other error still ends the run

This is the chosen option.

### Declared foreign keys

#### Declared keys scored by inference with a bonus

A declared key would be one more candidate, with a higher score.
A constraint is a fact the source states, not evidence to weigh, and inference prunes a pair by name similarity before it measures any overlap, so a declared key whose column name shares no token with its target would never be reported.
Rejected.

#### Declared keys reported as inferred relationships of confidence 100

That reports the same edges, but a reader could no longer tell a declared fact from an inference, which master-prompt.md section 6.3 asks for.
Rejected.

#### A separate kind, a fixed confidence and the signals as evidence

This is the chosen option.

## Choice

### Dialect ownership

The connector states which SQL it speaks, and the intelligence module owns every statement:

- `noetaxis_core::SqlDialect` (in `src/connector.rs`) is the enum `Generic`, `Sqlite`, `DuckDb` and `Postgres`.
  It names no engine crate and compiles with no feature.
- `Connection::dialect(&self) -> SqlDialect` is a trait method whose default is `Generic`.
  The SQLite, DuckDB and PostgreSQL connections override it with their own variant; nothing else changes in any connector except the PostgreSQL error mapping below.
- `noetaxis_core::intelligence::sql` builds every statement from the dialect and a `TableScope`, the whole table or its sample.
  The intelligence module still names no `duckdb`, `rusqlite` or `tokio_postgres` item and no item of an engine module, holds no `cfg(feature` attribute, and sends every statement through `Connection::execute` with the caller's `QueryOptions`.

The statements differ by dialect only as follows; the module documentation of `crates/noetaxis-core/src/intelligence.rs`, under "Dialects", is the specification.

| Dialect | Columns statement | Text cast | Numeric statistics | Top values |
| --- | --- | --- | --- | --- |
| Generic and DuckDB | `SELECT * FROM <table> LIMIT 0` | `CAST(... AS VARCHAR)` | `MIN`, `MAX`, `AVG` | ordered by count, then value |
| PostgreSQL | `SELECT * FROM <table> LIMIT 0` | `CAST(... AS VARCHAR)` | `CAST(AVG(...) AS DOUBLE PRECISION)`, and `MIN` and `MAX` of a decimal column cast to text | values compared with `COLLATE "C"`, byte by byte |
| SQLite | one row with the first non-null value of every column discovery lists | `CAST(... AS TEXT)`, and `hex()` for a BLOB value | `MIN`, `MAX`, `AVG` | ordered by count, then value |

On SQLite the connector types each column of that one row by the storage class of its value, so a declared `BOOLEAN` holding integers is `numeric` and a declared `TIMESTAMP` holding text is `text`.
A column with no non-null value is typed as the connector types an empty result: `Float64`, of kind `numeric`, when it is declared with a fractional numeric type, and `Null`, of kind `other`, otherwise.
A BLOB value is written as its hexadecimal digits, so its top values are strings such as `"89504E470D0A1A0A"`.

DuckDB sends exactly the statements of the generic dialect, byte for byte, so every DuckDB result of the first two milestones is unchanged.
The one statement outside the common subset is PostgreSQL's row estimate (see "Sampling"), which reads `pg_catalog.pg_class` and names the schema and the table as string literals.

### Row budget

`ProfileOptions { row_budget }` is the most rows profiling reads from one table.
Its default is `DEFAULT_ROW_BUDGET`, 1,000,000 rows.
The default is large enough that every dataset and fixture of this repository is read whole, the largest table being the 2500 rows of the PostgreSQL fixture's `analytics.events`, so the results of the first two milestones do not change.

The CLI flag `--row-budget <ROWS>`, a whole number of at least 1 with the default listed as `[default: 1000000]`, sets it for `profile`, `discover`, `model`, `resolve`, `metric` and `eval engine`.
An invalid value, such as 0, is a usage error with exit status 2 before any source is opened.

Per table, the first statement is the bounded count `SELECT COUNT(*) AS row_count FROM (SELECT 1 AS present FROM <table> LIMIT <budget + 1>) AS bounded`, which replaces the plain `COUNT(*)` of ADR 0010 and never reads more than one row past the budget.

- At or under the budget, the table is profiled whole with the statements of its dialect, and a table within the budget gets the same number of statements as before.
- Over the budget, every later statement about the table reads the derived table `(SELECT * FROM <table> <clause>) AS sampled` in its place, and one more statement, `SELECT COUNT(*)` on that sample, gives the sample size.

### Sampling

The dialect writes the sampling clause of a table over the budget (`sql::sampling`), with the seed `SAMPLE_SEED`, 1:

- **PostgreSQL** first reads the server's estimate, `pg_class.reltuples` of an ordinary table or a materialized view (`relkind IN ('r', 'm')`).
  With a positive estimate it samples with `TABLESAMPLE BERNOULLI(<budget * 100 / estimate, at most 100>) REPEATABLE(1) LIMIT <budget>`.
  Without one, for a table that was never analyzed, whose `reltuples` is -1, or for a view, which the statement does not match, it reads `LIMIT <budget>`.
- **DuckDB** samples with `USING SAMPLE reservoir(<budget> ROWS) REPEATABLE (1)`, which draws exactly the budget's rows from a table over it.
- **SQLite** and the **generic** dialect read `LIMIT <budget>`, the first rows the engine returns.

No statement names a table over the budget except its bounded count, its row estimate and statements that read its sample.
Relationship discovery reads the same rows: `TableProfile::scope` gives the whole table or its sample, each side of an overlap statement reads its own scope, and a sampled column is unique when its distinct count equals the sample size.

### Exactness

`Exactness` is one of `Exact`, `Sampled` and `Estimated`:

- **Exact**: counted or computed by the engine on the whole table.
  Every statistic of a table within the budget is exact.
- **Sampled**: computed on the sample of a table over the budget, describing the sample unscaled.
  It applies to each of the six column statistics, null count, distinct count, min, max, avg and top values, and `nullPercent` then divides by the sample size.
- **Estimated**: only ever the row count of a table over the budget, never a column statistic.
  On PostgreSQL it is the server's `reltuples` estimate when that is above the budget; it is read from the catalog, not counted, so it is not a bound in either direction.
  Otherwise, on PostgreSQL without an estimate above the budget, on DuckDB, on SQLite and in the generic dialect, it is the budget plus one, the number of rows the bounded count saw, which is a lower bound.

`TableProfile` carries `row_count_exactness`, `sample_size` (the rows of the sample, or `None` for a table read whole) and `sampling` (how the sample was read, or `None`), and `ColumnProfile` carries one `ColumnExactness` with the six markers.
A BERNOULLI sample holds a share of the table, so its size can be below the budget; a reservoir sample and a `LIMIT` sample of a table over the budget hold exactly the budget's rows.

### Observations

Profiling returns a `ProfileReport { profiles, observations }`, and discovery a `Discovery { relationships, observations }`.
An `Observation` names the table with its schema, the column or none, an `ObservationKind` and the reason, which is the engine's message and never holds a location or a credential.

These become observations, and the run goes on:

| Kind | When | Effect |
| --- | --- | --- |
| `permission-denied` | any statement of a table fails with `Error::PermissionDenied` | the table has no profile |
| `column-skipped` | a statement of one column fails with `Error::TypeMismatch` or `Error::Conversion`, such as `COUNT(DISTINCT ...)` on a PostgreSQL `json` column (SQLSTATE 42883) or a SQLite text value that is not valid UTF-8 | the column is left out of `columns`; `columnCount` still counts it |
| `column-skipped` | the columns statement fails with `Error::Conversion`, and then the probe of one column (`sql::column_probe`) fails with `Error::TypeMismatch` or `Error::Conversion` | as above, for that column; every other column is read on its own |
| `composite-foreign-key` | a declared foreign key has more than one column | it is not reported as a relationship |
| `foreign-key-unprofiled` | a declared foreign key has a table or column, on either side, with no profile | it is not reported as a relationship |
| `ambiguous-table-name` | a profiled table has the bare name of an earlier profiled table | both are still profiled and related, under keys that cannot tell them apart |

`Error::PermissionDenied` is a new variant of the core's `Error`.
It reads `query failed: <message>`, exactly as `Error::Query` does, so the output and exit status of `noetaxis query` do not change.
The PostgreSQL worker maps SQLSTATE 42501 (`insufficient_privilege`) to it; no other connector returns it.
The PostgreSQL connector runs every statement in its own read-only transaction, which it rolls back, so a refused statement leaves the session usable for the next table.

`Error::TypeMismatch` is a second new variant, for an operation that does not apply to the type of a value, and it also reads `query failed: <message>`.
The PostgreSQL worker maps SQLSTATE 42883 (`undefined_function`), 42804 (`datatype_mismatch`) and 42846 (`cannot_coerce`) to it, by code and never by message text.
No other connector returns it: SQLite has no such refusal, since its values are dynamically typed and a value it cannot read is `Error::Conversion`, and the DuckDB connector does not reclassify engine errors by their text.
Only these two variants mean "this column cannot be aggregated or read", so only they become a column observation.
A plain `Error::Query` of a column's statement may report a resource the session ran out of, such as DuckDB running out of `--duckdb-memory-limit`, which DuckDB reports as `Out of Memory Error: ...`, or PostgreSQL's insufficient resources (SQLSTATE class 53, such as `out_of_memory` or `temp_file_limit` exceeded) and program limits (class 54); it ends the run, so a limit the user set is never turned into a successful, partial profile.

Everything else still ends the run, unchanged: `Error::Timeout`, `Error::RowLimit` and `Error::Cancelled`, `Error::Query` of any statement, a column's own statements and the column probes included, a type mismatch of the bounded count, of the row estimate, of the sample count or of the columns statement, and every error of relationship discovery, the overlap statements included.
No statistic or overlap is ever replaced by zero or `null` because a statement failed: a column is profiled whole or left out with an observation.
The CLI writes observations in the document and never changes its exit status for one.

### Declared and inferred relationships

`Relationship` gains three fields: `kind` (`RelationshipKind::Declared` or `Inferred`), `provenance` (`Provenance::Constraint { name }`, `Inference` or `Override`) and `observed_at`, a `SystemTime` its caller gives.
`discover_relationships` now takes the tables' metadata beside their profiles, and reads their `Constraint::ForeignKey` entries.

- A foreign key of one column between two profiled tables is a relationship of kind `Declared`, with the provenance `Constraint` and its constraint name.
  The PostgreSQL connector reports the constraint name, such as `transfers_payer_fkey`; the SQLite connector reports no foreign-key name, even for one the schema states, so the name is `None` there.
- Its confidence is the constant `DECLARED_CONFIDENCE`, 100, never the weighted sum.
- Its four signals are measured as evidence only, with one overlap statement per declared key; its cardinality is one-to-one exactly when the foreign column is unique in the rows its profile describes.
- It passes through none of the name-similarity and overlap floors, the pruning, the confidence floor, the best-target selection and the one-to-one dedupe of inference, so it is reported even when its name similarity is 0.
- Inference runs as before, as if no key were declared, reusing the overlap measured for a declared key.
  Then every inferred edge between the two columns of a declared key, in either direction, is dropped, so no column pair is reported twice and no key appears under both kinds.
  When inference picks the declared pair as the best target of its foreign column, that column has no inferred edge; when it picks another target, that edge is reported beside the declared one.
- Relationships of both kinds are ordered together, by confidence descending, then by key ascending.

The semantic model, verdicts and the engine evaluation take the extended type unchanged: the model builds its associations from relationships of both kinds.

### Overrides

A verdicts override is a relationship of kind `Inferred` with the provenance `Override`, observed at the time of the run.
`parse_verdicts` accepts and ignores the keys `kind`, `provenance` and `observedAt` in an override, so a relationship copied from the output of `noetaxis discover` parses; it never becomes declared.
Verdicts are keyed by relationship key, whatever the kind: a rejected key drops a declared relationship as it drops an inferred one, and an override with the key of a declared relationship replaces it.

### Cross-source refusal

`discover_relationships` refuses tables and profiles of more than one `SourceId` with `Error::Routing` before any statement, with a message that starts with `CROSS_SOURCE_REFUSAL`, `cross-source discovery is out of scope until Phase 8`, and names the sources.
All data files of one DuckDB session share one `SourceId`, so files read together are one source.

The CLI opens one session over its paths, so it cannot reach that refusal with a mix of engines: `noetaxis discover <postgres-url> <local file>` is refused earlier by the router, before any source is opened, with `error: cannot route the query: cross-source execution is out of scope until Phase 8: ...`, empty stdout and exit status 1, as `query` is ([ADR 0008](0008-execution-routing.md)).

### Output

The JSON of `profile` and `discover` is additive: every key of ADR 0010 keeps its place and its value, and the new keys follow the existing ones of the same object.

```text
profile:  {"tables":[{"tableName":..,"rowCount":..,"columnCount":..,"columns":[{"name":..,"type":..,"kind":..,"nullCount":..,"nullPercent":..,"distinctCount":..,"min":..,"max":..,"avg":..,"topValues":[{"value":..,"count":..}],"exactness":{"nullCount":..,"distinctCount":..,"min":..,"max":..,"avg":..,"topValues":..}}],"rowCountExactness":..,"sampleSize":..}],"observations":[{"schema":..,"table":..,"column":..,"kind":..,"reason":..}]}
discover: {"relationships":[{"key":..,"from":{"table":..,"column":..},"to":{"table":..,"column":..},"confidence":..,"cardinality":..,"signals":{"valueOverlap":..,"nameSimilarity":..,"typeMatch":..,"cardinalityShape":..},"kind":..,"provenance":{"source":..,"constraint":..},"observedAt":..}],"observations":[{"schema":..,"table":..,"column":..,"kind":..,"reason":..}]}
```

- Every exactness marker is `exact`, `sampled` or `estimated`; `sampleSize` is a JSON integer, or `null` for a table read whole.
- An observation's `schema` is the schema of its table, `table` the bare name, `column` `null` for the whole table, `kind` one of the six kinds above and `reason` the engine's message.
  The `discover` document lists the observations of profiling first, then those of discovery.
- `kind` is `declared` or `inferred`; `provenance.source` is `constraint`, `inference` or `override`, and `provenance.constraint` is the constraint name or `null`.
- `observedAt` is a JSON integer of milliseconds since the Unix epoch, negative before it.
  It is taken once per run from the system clock, before the session is opened, so every relationship and override of one run carries the same value.
  It is the one value that differs between two runs: the same sources in the same order print the same bytes apart from `observedAt`, and `profile` still prints the same bytes on every run.
  The CLI tests and the parity check check it and then remove it before they compare.

The relationship key format, `from_table.from_column->to_table.to_column` with bare table names, does not change.
`model`, `resolve`, `metric` and `eval engine` print exactly what they printed before; they take `--row-budget` and print neither observations nor exactness.
The exit statuses of every command are unchanged.

The parity check's intended-difference registry gains seven entries, one per added key group, each of which checks the value every dataset there must give before removing it: `profile-table-exactness` (`exact` and a `null` sample size), `profile-column-exactness` (every marker `exact`), `profile-observations` and `discover-observations` (empty lists), `relationship-kind` (`inferred`), `relationship-provenance` (`inference` with no constraint) and `relationship-observed-at` (one integer per run).

### CI

No CI job, step or timeout changed: `.github/workflows/ci.yml` is untouched by this milestone.
The new tests run in the existing steps: the unit tests of the intelligence module in `cargo test -p noetaxis-core --no-default-features`, `tests/sqlite_profile.rs` and `tests/sqlite_relationships.rs` in the `sqlite` feature step, `tests/duckdb_profile.rs` in the `rust-duckdb-only` job, `tests/postgres_profile.rs` and `tests/postgres_relationships.rs` in the `postgres` feature step against the service container, and every one of them, with the CLI tests, in `cargo test --workspace`.
No dependency is added: no manifest and no `Cargo.lock` entry changed, and no new feature combination is built, so no job compiles DuckDB more often than before.

## Trade-offs

A defaulted trait method keeps every existing `Connection` compiling, but a connection that does not override it is sent the generic, DuckDB-flavored statements.
Each connector's override is asserted by a test, and the generic dialect is what DuckDB accepts.

All dialect knowledge sits in one engine-free file that the stub connection tests, at the cost of the intelligence module knowing, as text, how three engines spell a cast, an average, a collation and a sample.

A sample makes profiling of a large table bounded, but its statistics are not those of the table.
Discovery judges uniqueness and value overlap on samples, so a column unique in a sample may be taken as a key, and a foreign value whose key row is not in the key table's sample counts as unmatched; inferred relationships between sampled tables can differ from those of the whole tables.
`LIMIT` samples follow the engine's physical order, and a BERNOULLI percentage computed from a stale estimate below the true count gives a sample that `LIMIT` cuts off early, toward the first pages.

Observations let a run succeed with what it could read, but a consumer that ignores them sees a profile without a table or a column and no error.

`observedAt` records when a relationship was observed, as master-prompt.md asks, and the price is that two runs of `discover` no longer print the same bytes.

## Limitations

- Table names in the output and in relationship keys are still bare, so two tables of the same name in different schemas are reported with an `ambiguous-table-name` observation and keys that cannot tell them apart; schema-qualified keys are not in this milestone.
- There is no schema or table filter: a PostgreSQL source profiles every table and view its role can list, and one it may not read is an observation.
- A foreign key of more than one column is reported as an observation, never as a relationship.
- Only the PostgreSQL row count can be the engine's estimate; DuckDB's estimate is not read, so a DuckDB table over the budget reports the lower bound.
- `REPEATABLE` is sent on PostgreSQL and DuckDB, and a DuckDB sample is shown to be the same on a second run by a CLI test; no test runs a PostgreSQL sample twice, and a `LIMIT` sample is the first rows the engine returns, whose order no test pins.
- No test applies a verdicts file to a declared relationship; the rule under "Overrides" is the code's behavior, covered only for inferred relationships.
- The CLI's refusal of a PostgreSQL URL with a local file is the router's, so its message names cross-source execution rather than discovery.
- Cross-source discovery and value matching stay out of scope until Phase 8, and Ctrl-C is still not wired to cancellation in the CLI.
- The limitations of ADR 0010 about `INTERVAL`, unverified DuckDB types and integers above 2^53 still hold.

## Reversibility

A new dialect is one more `SqlDialect` variant and one more arm in the builders of `intelligence::sql`, with its connector's override; nothing is published, so the enum can change freely.
Moving the statements behind a connector interface later would replace the builders with calls through it; the statements, their order and the output would not change.
The default budget is one constant, which the CLI default follows and `limits::tests::the_row_budget_defaults_to_the_core_default_and_takes_a_positive_count` pins; changing it changes no statement for a table within the new budget.
A sampling clause is one match arm of `Sampling::clause`; replacing one changes only the statements of tables over the budget.
The new JSON keys are additive; renaming or removing one changes the CLI tests and the parity registry, and becomes a breaking change once another consumer reads the output.
`Error::PermissionDenied` and `Error::TypeMismatch` display as `Error::Query` does, so another connector can map its own privilege or type error to them without changing any printed text.

## Evidence

- [master-prompt.md](../master-prompt.md) section 6.1 (partial metadata and insufficient permissions), section 6.2 (row counts and estimates, sampling, resource budgets, no automatic full-table scans), section 6.3 (declared constraints, provenance and observation timestamps, declared versus inferred, cross-source matching as a controlled operation) and section 27, "Phase 3 - Data intelligence migration".
- `crates/noetaxis-core/src/connector.rs` (`SqlDialect`, `Connection::dialect`), `src/error.rs` (`Error::PermissionDenied`, `Error::TypeMismatch`), `src/postgres/worker.rs` (`query_error`, SQLSTATE 42501, and `is_type_mismatch`, SQLSTATE 42883, 42804 and 42846), `src/intelligence.rs` (module documentation), `src/intelligence/sql.rs`, `src/intelligence/profile.rs` and `src/intelligence/relationships.rs`; `crates/noetaxis-cli/src/intelligence.rs` and `src/limits.rs`.
- Each engine claim of this record comes from an executed test of this milestone or a command executed against the fixture while writing it:
  - The SQLite cast failure: `target/debug/noetaxis query crates/noetaxis-core/tests/fixtures/sample.db 'SELECT CAST("thumbnail" AS VARCHAR) AS v FROM "main"."Products"'` exits 1 with `found TEXT that is not valid UTF-8`; `tests/sqlite_profile.rs` `blob_top_values_are_written_in_hexadecimal` shows the `hex()` values.
  - SQLite typing by storage class and the empty-result rule: `tests/sqlite_profile.rs` `sample_db_is_profiled_natively_with_kinds_counts_and_ranges`, `a_column_of_mixed_storage_classes_is_profiled_as_text` and `a_column_that_cannot_be_read_is_an_observation_and_the_rest_is_profiled`.
  - PostgreSQL's average type: `SELECT AVG("id"), pg_typeof(AVG("id"))::text FROM "shop"."customers"` on the fixture prints `2.5000000000000000` and `'numeric'`, and the connector's type table maps an unconstrained `numeric` to `Utf8`; `tests/postgres_profile.rs` `every_table_of_the_fixture_is_profiled_natively` reads the cast average 2.5, the decimal text `"19.50"` and `"189.00"`, and byte-ordered top values.
  - PostgreSQL `json`: `COUNT(DISTINCT "doc")` fails with SQLSTATE 42883, and `tests/postgres_profile.rs` `a_json_column_is_an_observation_and_the_run_succeeds` turns it into a column observation.
  - DuckDB's memory limit: on a CSV file of 20,000 distinct labels, `noetaxis profile --duckdb-threads 1 --duckdb-memory-limit 3MiB` reads the catalog and then fails a column's statement with `Out of Memory Error: ...`, which is `Error::Query`; `crates/noetaxis-cli/tests/profile.rs` `the_duckdb_memory_limit_ends_profile_and_discover_with_status_1` asserts status 1 and nothing on stdout for both commands, and `intelligence::profile::tests::a_query_error_of_a_column_statement_ends_the_run` asserts the same on the stub for every column statement and probe.
  - PostgreSQL sampling: `TABLESAMPLE SYSTEM_ROWS(3)` fails with `tablesample method system_rows does not exist (SQLSTATE 42704)`; `pg_class.reltuples` is 2500 for the analyzed `analytics.events` and -1 for every other table of the fixture, and the view `shop.customer_orders` has `relkind` `v`; `tests/postgres_profile.rs` `a_table_over_the_budget_is_profiled_on_a_native_sample` runs `TABLESAMPLE BERNOULLI(0.12) REPEATABLE(1) LIMIT 3` on `analytics.events` with the estimate 2500 as its row count, and `LIMIT 3` on the view.
  - DuckDB sampling: `tests/duckdb_profile.rs` `a_table_over_the_budget_is_profiled_on_a_native_sample` runs `USING SAMPLE reservoir(3 ROWS) REPEATABLE (1)` on the bundled engine and gets samples of exactly 3 rows.
  - The PostgreSQL permission error: `tests/postgres_profile.rs` `a_missing_privilege_is_a_permission_error` and `an_unreadable_table_is_an_observation_and_the_rest_is_profiled`, as `noetaxis_reader`, which `crates/noetaxis-core/tests/fixtures/postgres.sql` grants no privilege on `ledger.payroll`.
  - PostgreSQL constraint names and SQLite's unnamed foreign keys: `tests/postgres_relationships.rs` `declared_foreign_keys_are_declared_and_the_undeclared_one_is_inferred` and `tests/sqlite_relationships.rs` `an_undeclared_referencing_column_is_inferred`.
- The fixture server is `postgres:18.7`; `select version()` reports `PostgreSQL 18.7 (Debian 18.7-1.pgdg13+5) on aarch64-unknown-linux-gnu`.
- `git diff --stat 43b920b HEAD -- .github Cargo.toml crates/noetaxis-core/Cargo.toml crates/noetaxis-cli/Cargo.toml Cargo.lock`, from the last commit of the second milestone, prints nothing, and `cargo tree -p noetaxis-core --no-default-features -e no-dev --depth 1` lists `arrow-array` 60.2.0, `arrow-schema` 60.2.0, `serde`, `serde_json` and `thiserror`, the same crates as before this milestone.

The implementation was checked at commit 870456b with these executed runs:

- `cargo test -p noetaxis-core --no-default-features` passed 198 unit tests, 151 of them in the `intelligence` module, among them `intelligence::profile::tests::every_dialect_sends_its_own_statements`, `a_table_over_the_budget_is_profiled_on_a_sample`, `a_permission_error_of_any_statement_skips_the_table_with_one_observation` and `every_failure_of_every_statement_is_returned_unchanged`, and `intelligence::relationships::tests::a_declared_foreign_key_bypasses_the_floors_and_the_scoring`, `a_declared_key_is_not_reported_again_as_inferred`, `foreign_keys_that_cannot_be_reported_are_observations`, `cross_source_discovery_is_refused` and `sampled_tables_are_related_on_their_samples`.
- `cargo test -p noetaxis-core --no-default-features --features sqlite --test sqlite_profile --test sqlite_relationships` passed 8 and 2 tests, `a_profile_past_its_statement_timeout_fails_with_the_timeout` and `a_profile_cancelled_from_another_thread_fails_with_the_cancellation` among them.
- `cargo test -p noetaxis-core --no-default-features --features duckdb --test duckdb_profile` passed 4 tests, among them `a_duckdb_database_is_profiled_with_the_generic_statements` and `csv_files_are_profiled_and_related_with_the_generic_statements`, which assert that the DuckDB dialect sends the generic statements byte for byte, and `every_profile_of_the_hard_dataset_is_exact_under_the_default_budget`.
- `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-core --no-default-features --features postgres --test postgres_profile --test postgres_relationships --test postgres_redaction` passed 5, 2 and 4 tests, `discovery_over_two_sources_is_refused` and `a_password_in_the_url_never_appears` among them.
- `target/debug/noetaxis discover crates/noetaxis-core/tests/fixtures/sample.db` exited 0 with three declared relationships with a `null` constraint name, the inferred `Shipments.order_id->Orders.id` and one `composite-foreign-key` observation for `Shipments`.
  `target/debug/noetaxis profile crates/noetaxis-core/tests/fixtures/warehouse.duckdb` exited 0 with every marker `exact`.
  On the PostgreSQL fixture, `profile` exited 0 with 12 tables, all `exact`, and one `column-skipped` observation for `analytics.type_samples.doc`; `discover` exited 0 with the five declared foreign keys of the fixture, each with its constraint name, and six inferred relationships, `statements.account_id->accounts.id` among them.
  `target/debug/noetaxis discover postgres://reader@db.invalid:5432/shop fixtures/data/users.csv` exited 1 with the router's cross-source line.
- `target/debug/noetaxis eval engine` and the same command on `evals/dataset-hard` with its case file and glossary still end with `engine: 18/18 passed (100.0%)` and `engine: 25/25 passed (100.0%)` and exit 0 ([engine-eval.md](../migration/engine-eval.md)).
- The parity check, `cargo build -p noetaxis-cli && node --import tsx --test test/parity/rust-parity.test.ts`, now holds 18 intended differences, the 11 of the first two milestones and the 7 above; its run belongs to the verification of this milestone, not to this record.
