# ADR 0010: Intelligence engine boundary, profiling SQL and the profile and discover commands

Status: Accepted (2026-12-16)

The second milestone of Phase 3 extends the same module with the semantic model, curation, term resolution, metric compilation and the engine evaluation, and adds the `model`, `resolve`, `metric` and `eval engine` commands; [ADR 0011](0011-semantic-layer-and-engine-evaluation.md) records those decisions, and the boundary of this record holds for them unchanged.
The third milestone runs the same engine natively on SQLite and PostgreSQL through a dialect each connection names, bounds what profiling reads with a row budget, reports what it cannot read as observations instead of failing, and reports declared foreign keys apart from inferred relationships; [ADR 0012](0012-profiling-dialect-layer-and-resource-budget.md) records those decisions, which change "The profiling SQL layer" and "Errors" below and lift the limitations marked under "Limitations", while the crate boundary and the kind mapping of this record hold unchanged.

## Context

Phase 3 of [master-prompt.md](../master-prompt.md) section 27 migrates the data intelligence of the TypeScript implementation and asks for a reusable intelligence engine.
Its first milestone ports two parts of it: column profiling (`src/engine/duckdb/profile.ts`) and relationship discovery (`src/core/discovery/signals.ts` and `src/core/discovery/relationships.ts`), with the same signals, weights, floors, pruning, best-target selection, one-to-one dedupe and relationship key format.
[overview.md](../architecture/overview.md) gives this work to libnoetaxis, says that layers are not crates, and forbids libnoetaxis any concrete database driver; engine access reaches it through interfaces a caller supplies.
The oracle already works that way: its profiling and discovery take an injected `QueryRunner`, a function from SQL text to rows, and never touch a connection.
The Rust core has the matching interface: `Connection::discover` reads tables and columns, and `Connection::execute` runs one statement under the caller's `QueryOptions` and returns a bounded Arrow `RecordBatch` stream.

Four questions need an answer before code is written:

1. Whether the intelligence code is a new crate or a module of `noetaxis-core`, judged against the split criteria of [ADR 0002](0002-initial-crate-boundaries.md).
2. Who owns the SQL that profiling and value overlap send to an engine.
3. How a column's kind (numeric, date, boolean, text or other) is decided, since the oracle decides it with a regular expression over DuckDB type names (`classifyType` in `src/core/sql/sql-utils.ts`).
4. The names, arguments and machine-readable output of the two new CLI commands, and how CI runs their tests.

## Alternatives

### Crate boundary

#### A new crate on top of the core

A `noetaxis-intelligence` crate would depend on `noetaxis-core` and hold profiling and discovery.
It would make engine independence a crate boundary rather than a module boundary.
No ADR 0002 criterion holds for it (see "Choice"), so it would be the early split that ADR 0002 and the master prompt warn against, and AGENTS.md would lose its two-member workspace for no measured gain.
Rejected.

#### A feature-gated module in the core

The module would be compiled only with a new `intelligence` feature.
It needs no dependency the default build lacks, so the feature would gate nothing heavy, and it would add one more feature combination that CI has to lint and test.
Rejected.

#### Code in the CLI

Profiling and discovery would live in `crates/noetaxis-cli`.
That is the least code, but the daemon of Phase 4 and the MCP server of Phase 5 could only reuse it by depending on the CLI, which is the reason ADR 0008 rejected routing in the CLI.
Rejected.

#### A module of the core compiled in every build

This is the chosen option.

### Profiling SQL

#### A dialect interface on each connector

Each connector would expose statements or a dialect description for counting, distinct counts, casts and joins.
It would add an interface that only one tested engine fills, and would change every connector before a second engine is a target.
Rejected for this milestone; it stays the path once a second engine is a tested target (see "Reversibility").

#### Statements built by the intelligence module

This is the chosen option.

### Column kind

#### A port of `classifyType` over the declared type text

The kind would come from `ColumnMetadata::declared_type`, the engine's verbatim type text, matched with the oracle's regular expressions.
That ties the engine to DuckDB type names, which other engines spell differently, and copies the oracle's substring matches, such as `INT` inside `INTERVAL`.
Rejected.

#### The Arrow `DataType` of the column

This is the chosen option.

## Choice

### The crate boundary

The ADR 0002 split criteria, one by one:

1. A second consumer that needs part of the core without the rest: no consumer exists that needs the intelligence code without the core, because it is written against the core's `Connection` trait, and no consumer is harmed by getting it with the core, because it adds no dependency.
   Does not hold.
2. A heavy or native dependency reaching the core's default build: the intelligence code uses only `Connection`, `QueryOptions`, the metadata types, `Error` and the Arrow crates `arrow-array` and `arrow-schema`, all of which the default build of `noetaxis-core` already has.
   It adds no dependency to `noetaxis-core`.
   Does not hold.
3. An independent release cadence or version: every crate has `publish = false`, and no protocol is shared with a client.
   Does not hold.
4. A platform boundary: the code is plain Rust over traits and builds wherever the core builds.
   Does not hold.
5. A compile time or ownership bottleneck: nothing is measured that would show one, and the code is small next to the connectors.
   Does not hold.

So the intelligence engine is the module `noetaxis_core::intelligence`, in `crates/noetaxis-core/src/intelligence.rs` with its submodules under `crates/noetaxis-core/src/intelligence/`, following the `duckdb.rs` and `duckdb/` layout of the crate.
It is compiled in every build of `noetaxis-core`, with no Cargo feature, as `route` is ([ADR 0008](0008-execution-routing.md)).
It uses only `Connection`, `QueryOptions`, the metadata types, `Error` and Arrow; it names no `duckdb`, `rusqlite` or `tokio_postgres` item, no item of the feature-gated `sqlite`, `duckdb` and `postgres` modules, and holds no `cfg(feature` attribute.
It takes the connection and the caller's `QueryOptions`, reads tables and columns with `discover`, and sends every statement through `execute`.
The workspace keeps exactly two members, `noetaxis-core` and `noetaxis-cli`.

Because the engine modules are feature-gated, a build of `noetaxis-core` with `--no-default-features` cannot compile intelligence code that names one of them, so `cargo test -p noetaxis-core --no-default-features` both proves the boundary and runs the intelligence unit tests with no engine linked; `cargo tree -p noetaxis-core --no-default-features -e no-dev` shows that no engine crate is in that build.

A crate is split out later when an ADR 0002 criterion starts to hold, for example:

- a heavy dependency enters the intelligence code, such as an embedding model, a graph store or a large compute crate, which would otherwise reach the core's default build (criterion 2);
- a consumer such as the daemon of Phase 4 or an FFI layer needs the core types and connectors without the intelligence engine, or the reverse (criterion 1).

### The profiling SQL layer

The intelligence module owns the SQL it sends, in one submodule, `noetaxis_core::intelligence::sql`.
It builds every statement as text, ported from the oracle's statements, and every statement is a single SELECT, so the read-only check and the containment of each connector apply to it unchanged.
Connectors expose nothing new: no dialect interface, no new capability and no new method.

The statements use one common SQL subset: `COUNT(*)`, `COUNT(column)`, `COUNT(DISTINCT ...)`, `MIN`, `MAX`, `AVG`, `CAST(... AS VARCHAR)`, `GROUP BY`, `LEFT JOIN` of a derived table, `LIMIT`, and the oracle's `WHERE ... IS NOT NULL`, `CASE WHEN`, `DISTINCT` and `ORDER BY`.
Every identifier is double-quoted with embedded double quotes doubled, as the oracle's `quoteIdent` does.
A table is referenced with its schema, as `"main"."users"`, from the schema and table name that `discover` reports, because the Rust metadata model names every table by schema ([parity registry](https://github.com/kiyeonjeon21/noetaxis/blob/typescript-final/test/parity/rust-parity.test.ts), entry `schema-qualifier`).

The statements are those of the oracle, with these changes:

- The row count is `SELECT COUNT(*)` on the table, as the oracle's `countRows` in `src/engine/duckdb/load.ts`.
- The column list and each column's Arrow type come from the result schema of `SELECT * FROM <table> LIMIT 0`, because `DESCRIBE`, which the oracle uses, is not a SELECT.
- The date statement casts `MIN` and `MAX` to `VARCHAR`, so the text of a date comes from the engine and the module formats no calendar value (see "Output" below).

In this milestone the only tested target is embedded DuckDB over CSV, Parquet and JSON files; the oracle loads files into tables, while the Rust connector exposes each file as a view that every statement reads again.

### The column kind

A column's kind is a function of its Arrow `DataType`, read from the result schema of `SELECT * FROM <table> LIMIT 0`, never of the declared type text:

| Arrow `DataType` | Kind |
| --- | --- |
| `Int8`, `Int16`, `Int32`, `Int64`, `UInt8`, `UInt16`, `UInt32`, `UInt64` | `numeric` |
| `Float16`, `Float32`, `Float64` | `numeric` |
| `Decimal32`, `Decimal64`, `Decimal128`, `Decimal256` | `numeric` |
| `Date32`, `Date64`, `Timestamp` with any unit and time zone | `date` |
| `Time32`, `Time64`, `Duration`, `Interval` | `date` |
| `Boolean` | `boolean` |
| `Utf8`, `LargeUtf8`, `Utf8View` | `text` |
| Everything else, such as `Null`, the binary types, lists, structs, maps, unions, dictionaries and run-end encoded arrays | `other` |

The `date` row follows the oracle's date pattern, which names `TIMESTAMP`, `DATE`, `TIME` and `INTERVAL`.
For `INTERVAL` the oracle's bucket is in fact `numeric`: its numeric pattern contains `INT`, which matches inside `INTERVAL` and is tested first.
The Rust mapping puts intervals and durations with the other time types on purpose; where the parity check meets such a column, the difference is an entry of its intended-difference registry.

The kind decides, as in the oracle, which statistics a column gets: `numeric` gets `min`, `max` and `avg`, `date` gets `min` and `max`, and `text`, `boolean` and `other` get `topValues`.
The column's `type` is its declared type text as `discover` reports it, the same text `noetaxis schema` prints; it is shown and compared for equality in `typeMatch`, upper-cased on both sides as the oracle does, and never parsed.

### The CLI commands

Two commands are added:

- `noetaxis profile <PATH>...` prints the profile of every table of the given sources.
- `noetaxis discover <PATH>...` prints the relationships inferred between those tables.

Each takes one or more paths like `noetaxis query`, detects and routes them through the same code, and opens one session over all of them with `Connector::from_configs`.
Each takes the five limit flags of `noetaxis query` (`--max-batch-rows`, `--max-rows`, `--statement-timeout-ms`, `--duckdb-memory-limit`, `--duckdb-threads`) with the same parsing and the same refusal of the DuckDB flags on another engine.
`QueryOptions` apply to each statement on its own: `--statement-timeout-ms` bounds every statement, and `--max-rows` cuts off any statement that returns more rows, which only a value below 5, the size of the top values, can cause.
Neither command persists anything.

#### Output

Each command writes one JSON document on stdout, followed by one newline, and nothing else.
Field names are the oracle's, and fields appear in this order:

```text
profile:  {"tables":[{"tableName":..,"rowCount":..,"columnCount":..,"columns":[{"name":..,"type":..,"kind":..,"nullCount":..,"nullPercent":..,"distinctCount":..,"min":..,"max":..,"avg":..,"topValues":[{"value":..,"count":..}]}]}]}
discover: {"relationships":[{"key":..,"from":{"table":..,"column":..},"to":{"table":..,"column":..},"confidence":..,"cardinality":..,"signals":{"valueOverlap":..,"nameSimilarity":..,"typeMatch":..,"cardinalityShape":..}}]}
```

- `tableName` and the `table` of an endpoint are the bare table name as `discover` reports it, without its schema, as in the oracle's flat namespace; for a data file it is the file stem.
- `rowCount`, `columnCount`, `nullCount`, `distinctCount` and a top value's `count` are JSON integers; `confidence` is a JSON integer from 0 to 100.
- `nullPercent` is `(nullCount / rowCount) * 100` in that order, and 0 for an empty table, as in the oracle.
- `kind` is one of `numeric`, `date`, `boolean`, `text` and `other`; `cardinality` is `many-to-one`, or `one-to-one` when `cardinalityShape` is 0.8, as in the oracle.
- `min` and `max` depend on the kind:
  - `numeric`: a JSON number for an integer or floating-point column; for a decimal column a JSON string holding the value with its declared scale, such as `"1425.50"` for `DECIMAL(10,2)`, which is what the oracle gives; `null` when the column has no non-null value.
  - `date`: a JSON string holding the engine's `VARCHAR` cast of the value, such as `"2025-01-10"` for a `DATE` and `"2023-01-02 03:04:05"` for a `TIMESTAMP`, which is what the oracle gives; `null` when the column has no non-null value.
  - `boolean`, `text` and `other`: `null`.
- `avg` is a JSON number for a `numeric` column with a non-null value, and `null` otherwise.
- `topValues` holds up to five objects with the value cast to `VARCHAR` as a JSON string and its count, ordered by count descending, then value ascending, as the oracle's statement orders them, for `boolean`, `text` and `other` columns, and is `[]` for `numeric` and `date` columns.
- The four signals are JSON numbers from 0 to 1.
- `key` is `from_table.from_column->to_table.to_column`, the oracle's `relationshipKey`.
- The oracle's `generatedAt` timestamp is not printed, so that the same input prints the same bytes.

Order:

- Tables are in argument order, and columns in the order of the table's result schema.
- Relationships are ordered by confidence descending, then by key ascending, compared as byte strings.
  The oracle orders by confidence only and keeps insertion order among equal confidences; the set of relationships is the same.
- Ties inside discovery follow the oracle: candidates are generated in the oracle's loop order (key table, key column, foreign table, foreign column, each in table and column order), the best target of a foreign column is the edge with the highest confidence, then the highest name similarity, the first one on a full tie, and of two edges between the same two columns in opposite directions the one with the higher confidence is kept, the first one on equal confidence.
  Since table order is argument order, a tie is broken by the order of the paths.

Confidence is the oracle's weighted sum, computed in its operation order, `0.55 * valueOverlap + 0.25 * nameSimilarity + 0.1 * typeMatch + 0.1 * cardinalityShape`, multiplied by 100 and rounded half away from zero (`f64::round`).
For non-negative values, and every signal is non-negative, that equals the oracle's `Math.round`.

#### Errors

Every error from `discover`, from `execute` or from reading a result stream ends the run and is reported; no statistic or overlap is ever replaced by zero or `null` because a statement failed.
This differs from the oracle on purpose: the oracle logs a failed null count, distinct count or top-value query and goes on with zero, and treats a failed overlap query as an overlap of 0.
In particular `Error::Timeout`, `Error::RowLimit` and `Error::Cancelled` reach the caller unchanged.
The document is written only after every statement has finished, so a failed run leaves stdout empty, writes one `error:` line to stderr, and exits with the status of `noetaxis query` for that error: 4 for a statement timeout, 3 for a row limit, 2 for a usage error and 1 for any other error.

### CI

No CI job or step is added.
The intelligence unit tests run in the existing `cargo test -p noetaxis-core --no-default-features` step and in `cargo test --workspace` of the `rust` job; the CLI tests of the new commands run in `cargo test --workspace`; the `parity` job runs the same parity command on the extended file.
No new package or feature combination is built, so no job compiles DuckDB more often than before ([ADR 0007](0007-embedded-duckdb.md), "Build time").
Job timeouts are unchanged.
No dependency is added to `[workspace.dependencies]`; `serde_json`, which writing JSON needs, is already pinned there.

## Trade-offs

A module boundary is weaker than a crate boundary: nothing in the type system stops intelligence code from reaching a feature-gated engine module when that feature is on.
The `--no-default-features` build, which cannot compile such a reference, and a grep over the module's files are what keep the boundary honest.

Building SQL in the intelligence module keeps connectors unchanged and puts the whole port in one place, but the statements are written for the engine the oracle ran on; a second engine may need a dialect seam.

Deriving the kind from Arrow makes it independent of type spelling, but costs one `LIMIT 0` statement per table and differs from the oracle where the oracle's regular expressions misfire, such as `INTERVAL`.

Propagating every error makes a statistic trustworthy when it is printed, but one failing column fails the whole run, where the oracle would print the other columns.

Rescanning each file's view per statement keeps the connector read-only and unchanged, at the cost of reading each file once per statement rather than once per load.

One JSON document per run is simple to parse and to compare, but it is held in memory and printed only at the end.

## Limitations

- Only embedded DuckDB over CSV, Parquet and JSON files is a tested target.
  The commands route a SQLite database, a DuckDB database file or a PostgreSQL URL as `query` does, but whether those engines accept every statement and give the same statistics is not tested in this milestone.
  Lifted by [ADR 0012](0012-profiling-dialect-layer-and-resource-budget.md): SQLite and PostgreSQL get statements in their own dialect, and profiling and discovery are tested on a SQLite database, a DuckDB database file, CSV, Parquet and JSON files and the PostgreSQL fixture.
- Table names are bare, without schema, so two tables of the same name in different schemas of one source cannot be told apart in the output; the tested sources have the one schema `main`.
  Since [ADR 0012](0012-profiling-dialect-layer-and-resource-budget.md) such a table is reported with an `ambiguous-table-name` observation, but its names and keys are still bare.
- The kind of an `INTERVAL` column differs from the oracle's (`date` here, `numeric` there).
- The Arrow types DuckDB v2.0.1 gives for `HUGEINT`, `UUID`, `JSON` and `ENUM` columns are not verified in this run, so their kind and their `min` and `max` form may differ from the oracle's; no dataset of this milestone has such a column.
- An integer above 2^53 is printed exactly, while the oracle converts it to a JavaScript number and loses precision; no dataset of this milestone has such a value.
- Ties broken by table order depend on the order of the paths, as the oracle's depend on the order in which its folder is read.
- No sampling budget, no exact, sampled or estimated markers, no declared foreign keys and no persistence; these belong to later milestones.
  Lifted by [ADR 0012](0012-profiling-dialect-layer-and-resource-budget.md) except persistence: a row budget with sampling, exactness markers with the sample size, and declared foreign keys reported as relationships of kind `declared`.
- A directory argument, TSV, JSONL and NDJSON files and the oracle's sanitized table names are not supported; a file stem must be a plain identifier ([ADR 0007](0007-embedded-duckdb.md)).
- Ctrl-C is not wired to cancellation in the CLI, as for `query` ([ADR 0008](0008-execution-routing.md)).

## Reversibility

Moving `noetaxis_core::intelligence` into its own crate is mechanical: the module moves, the new crate depends on `noetaxis-core`, and the CLI's dependency list changes.
Adding a dialect seam later replaces the builders of `intelligence::sql` with calls through it; the statements, the order of their use and the output do not change.
The kind mapping is one function with its unit tests; changing a row changes those tests and the parity registry.
The output format of `profile` and `discover` is a contract only for the tests and the parity check today, since nothing is published; renaming a field or changing a representation changes them, and becomes a breaking change once another consumer reads the output.

## Evidence

- [master-prompt.md](../master-prompt.md) section 27, "Phase 3 - Data intelligence migration": migrate profiling and relationship discovery, and deliver a reusable intelligence engine.
- [overview.md](../architecture/overview.md), "libnoetaxis": the intelligence belongs to libnoetaxis, layers are not crates, and libnoetaxis owns no concrete database driver.
- [ADR 0002](0002-initial-crate-boundaries.md), "Choice": the five split criteria.
- [ADR 0008](0008-execution-routing.md), "The engine-agnostic boundary": the precedent of an always-compiled, engine-free core module.
- The oracle's code: `src/engine/duckdb/profile.ts` (statements, kind-dependent statistics, swallowed errors), `src/core/discovery/signals.ts` (signals, weights, floors, `Math.round`), `src/core/discovery/relationships.ts` (pruning, overlap statement, best target, dedupe, ordering, `relationshipKey`), `src/core/sql/sql-utils.ts` (`quoteIdent`, `classifyType`) and `src/engine/duckdb/load.ts` (`DESCRIBE`, `countRows`, tables loaded in folder order).
- `crates/noetaxis-core/src/connector.rs` and `crates/noetaxis-core/src/stream.rs`: `Connection::discover`, `Connection::execute(&mut self, sql, &QueryOptions)` and the limits of `QueryOptions`; `crates/noetaxis-core/src/duckdb.rs`: one view per file named by its stem, and `execute` runs only a single SELECT statement.
- `cargo tree -p noetaxis-core --no-default-features -e no-dev --depth 1`, run in this milestone before any intelligence code existed, lists `arrow-array` 60.2.0, `arrow-schema` 60.2.0, `serde` and `thiserror` only.
- The Arrow 60.2.0 `DataType` variants in the table are those of `src/datatype.rs` of the `arrow-schema` 60.2.0 crate source.
- The oracle buckets `INTERVAL` as `numeric`: its numeric pattern from `classifyType`, run with Node in this milestone, matches `INTERVAL` and not `TIME`, `DATE` or `TIMESTAMP WITH TIME ZONE`, and the oracle's profile of an `INTERVAL` column below reports kind `numeric`.
- The oracle's output forms, observed in this milestone by running its `loadFolder`, `profileTable` and `discoverRelationships` with Node (DuckDB v1.5.3) from a script outside the repository:
  - the three datasets `fixtures/data`, `evals/dataset` and `evals/dataset-hard` hold only the declared types `BIGINT`, `DOUBLE`, `VARCHAR`, `DATE` and `BOOLEAN`;
  - an integer column's `min` and `max` are numbers, a `DATE` column's are strings such as `"2025-01-10"`, and `boolean` and `text` columns get `topValues` and `null` statistics;
  - on an in-memory table, a `DECIMAL(10,2)` column's `min` and `max` are the strings `"3.25"` and `"1425.50"` with a number `avg`, a `TIMESTAMP` column's are `"2023-01-02 03:04:05"` and `"2024-01-02 03:04:05"`, a `TIME` column's are `"01:02:03"` and `"04:02:03"`, and an `INTERVAL` column is `numeric` with `min` `"3 days"` and `avg` `null`;
  - on `fixtures/data` the relationships are exactly `payments.user_id->users.id` and `events.user_id->users.id`, both with confidence 100.
- `.github/workflows/ci.yml`: the jobs `verify`, `rust`, `rust-duckdb-only` and `parity`, with timeouts of 15, 30, 30 and 30 minutes, and the `rust` job's `cargo test -p noetaxis-core --no-default-features` step.

The implementation was then checked in this milestone with these executed runs:

- `cargo tree -p noetaxis-core --no-default-features -e no-dev --depth 1`, run again with the `intelligence` module in place, lists the same four crates, `arrow-array` 60.2.0, `arrow-schema` 60.2.0, `serde` and `thiserror`, so the module added no dependency and no engine to the core's default build.
- `cargo test -p noetaxis-core --no-default-features` builds the core with no engine linked and runs 29 unit tests of the `intelligence` module among its 76 unit tests, all passing: the kind mapping, the statement builders, profiling and discovery on a stub `Connection`, the signal functions ported from `test/discovery.test.ts`, and the return of `Error::Timeout`, `Error::RowLimit` and `Error::Cancelled` unchanged from a failing statement.
- `target/debug/noetaxis discover` printed 2 relationships on `fixtures/data`, both with confidence 100 and cardinality `many-to-one`; 7 on `evals/dataset`, five with confidence 100 and `orders.billing_region_id->regions.id` and `orders.shipping_region_id->regions.id` with 93; and 10 on `evals/dataset-hard`, among them every edge the relationship cases of `evals/cases/engine-hard.json` expect, and not `inv_staging.id->inv.id`.
  `target/debug/noetaxis profile` printed 3, 7 and 11 tables for the same datasets, whose columns have only the declared types `BIGINT`, `DOUBLE`, `VARCHAR`, `DATE` and `BOOLEAN`, with the kinds `numeric`, `numeric`, `text`, `date` and `boolean`.
- The parity check, `cargo build -p noetaxis-cli && node --import tsx --test test/parity/rust-parity.test.ts`, compares the output of `profile` and `discover` with the oracle's live `loadFolder`, `profileTable`, `discoverRelationships` and `relationshipKey` on `fixtures/data`, `evals/dataset` and `evals/dataset-hard`.
  Its first run with the new comparisons failed only the three `discover` tests, and only on the order of relationships of equal confidence: the oracle keeps the insertion order of its map among equal confidences, and Rust orders them by key, as "Order" above fixes.
  Every profile, with every row count, column kind and statistic, and every relationship key, confidence, cardinality and signal value were equal on all three datasets.
- Two entries were added to the parity check's intended-difference registry, and none for `classifyType`, since every column kind of the three datasets was equal on both sides:
  - `profile-generated-at`: the oracle stamps each table profile with `generatedAt`, the caller's clock, which Rust does not print so that a run is byte-identical to the next.
  - `relationship-order`: the oracle's relationships are put in the documented Rust order, confidence descending and then key ascending, before the ordered comparison.
  The list of comparisons the check did not make, row counts, profiling statistics and inferred relationships, was dropped, since all three are now compared.
- With the two entries, the parity check passed all 18 tests, including "every intended difference was hit at least once", which confirms that every registry entry, the two new ones included, changed something in a comparison.
