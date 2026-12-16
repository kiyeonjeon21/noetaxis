# ADR 0011: Semantic layer, curation, term resolution, metric compilation and the engine evaluation commands

Status: Accepted (2026-12-16)

## Context

The first milestone of Phase 3 ported column profiling and relationship discovery into the engine-agnostic module `noetaxis_core::intelligence` and added `noetaxis profile` and `noetaxis discover` ([ADR 0010](0010-intelligence-engine-boundary.md)).
The second milestone ports the rest of the oracle's deterministic intelligence: the semantic model (`src/core/discovery/semantic-model.ts`), the two curation layers (`verdicts.ts` and `glossary.ts`) applied in the order of the oracle's `prepareDataset` (`src/adapters/dataset.ts`), the term catalog and lexical term resolution (`term-catalog.ts` and `term-search.ts`), the metric compiler (`compile-metric.ts`) and the grading of the deterministic engine evaluation (`src/evals/run-engine.ts`).
ADR 0010 already decides where this code lives: in the same module, compiled in every build, written against `Connection`, `QueryOptions`, the metadata types, `Error` and Arrow only.
This record decides what ADR 0010 does not cover:

1. The names, arguments and output of the CLI commands that expose the new code, and their exit statuses.
2. How tables are named in the semantic layer and in the SQL the metric compiler builds.
3. Which oracle branches are not ported.
4. In which order `noetaxis eval engine` reads the files of a dataset directory.
5. How a curation file or a case file that does not have the expected shape is handled.

## Alternatives

### The commands

#### One `inspect` command that writes `.datactx/`

A port of the oracle's `inspect` would derive everything at once and write `schema.json`, `relationships.json` and `semantic-model.yaml`.
Writing artifacts, the `.datactx/` format and YAML rendering belong to later milestones, and a command that stores files would break the rule that every command of this milestone computes and prints only.
Rejected.

#### One command per derived result, printed on stdout

`model`, `resolve` and `metric` each print one result, and `eval engine` grades a dataset.
This is the chosen option.

### Table names in the semantic layer

#### Schema-qualified names

The semantic layer would name tables by their `TableId`, schema included, as `noetaxis schema` does.
Every identifier the oracle's curation and evaluation inputs use is a bare table name: relationship keys in `verdicts.json`, `mapsTo.table` of a glossary entry, the `table` and `resolvesTo` of a case, and the `formatTarget` strings resolution is graded on.
Qualified names would make every committed input fail to match.
Rejected.

#### Bare names

This is the chosen option.

### The order of a dataset directory

#### The order the file system lists

The oracle's `loadFolder` (`src/engine/duckdb/load.ts`) loads files in the order Node's `readdir` returns them, with no sort of its own.
Relationship discovery breaks ties by table order (ADR 0010, "Order"), so an order that depends on the platform or the file system could change a result.
Rejected.

#### Ascending file name

This is the chosen option.

## Choice

### The commands

Four commands are added to `noetaxis`; none stores anything.

- `noetaxis model [OPTIONS] <PATH>...` prints the semantic model of the given sources.
- `noetaxis resolve [OPTIONS] --term <TERM> <PATH>...` prints the catalog terms a business term names.
- `noetaxis metric [OPTIONS] --metric <NAME> [--dimension <NAME>]... <PATH>...` prints the SQL a measure compiles to, grouped by the dimensions in the order given.
- `noetaxis eval engine [--dataset <DIR>] [--cases-file <FILE>] [--glossary <FILE>] [OPTIONS]` grades what the engine derives from a dataset directory against a case file, with the oracle's defaults `evals/dataset` and `evals/cases/engine.json` and no glossary by default.

`model`, `resolve` and `metric` take paths exactly as `profile` and `discover` do, detected and routed by the same code and opened as one session with `Connector::from_configs`, and two curation flags under the help heading `Curation`: `--verdicts <FILE>` and `--glossary <FILE>`.
All four take the five limit flags of `noetaxis query`, applied to each statement on its own.
`eval engine` takes `--glossary` but no `--verdicts`, as the oracle's suite takes a glossary file and reads no verdicts.
`metric` takes no filter flag: the compiler supports filters, and they are tested in the core, but no oracle surface exposes them on a command line.

Each command runs the core's `prepare`, which does the oracle's order in one session: profile the tables, discover their relationships, apply the verdicts, build the model from the table names, the curated relationships and the profiles, then merge the glossary with the confidence floor 0.5.
The curation files and the case file are read and parsed before any source is opened.

### Output

`model` and `resolve` write one JSON document on stdout followed by one newline, with keys in this order:

```text
model:   {"entities":[{"name":..,"table":..,"description":..,"synonyms":[..],"dimensions":[{"name":..,"column":..,"kind":..,"grain":..,"values":[..],"description":..,"synonyms":[..]}],"measures":[{"name":..,"agg":..,"column":..,"grain":..,"description":..,"synonyms":[..]}],"belongsTo":[..],"hasMany":[..],"hasOne":[..]}]}
resolve: {"matches":[{"term":..,"kind":..,"target":{"entity":..,"table":..,"column":..,"metric":..},"resolvesTo":..,"score":..}]}
```

- An optional key is written only when it is set, as the oracle's JSON leaves an `undefined` field out: an entity's `description`, a dimension's `grain`, `values`, `description` and `synonyms`, a measure's `column`, `description` and `synonyms`, and a target's `column` and `metric`.
- The oracle's `generatedAt` is not printed, so the same inputs print the same bytes.
- `resolvesTo` is the oracle's `formatTarget`: the metric when there is one, else `table.column`, else the table.
  At most five matches are printed, and a term that shares no word with the catalog prints `{"matches":[]}` and exits 0.

`metric` writes the SQL on one line followed by one newline, and nothing else.
A refusal, such as a fan-out, an ambiguous join, a table not joinable in one hop or an unknown metric or dimension, writes nothing on stdout and the compiler's reason as one `error:` line on stderr, and exits with status 1.

`eval engine` writes one line per case in case order, `<id>`, a tab, `pass`, `fail` or `error`, a tab and the first line of the detail; then each detail of several lines in full; then an empty line and the oracle's summary line, `engine: <passed>/<total> passed (<percent>%)`, followed by `, <n> failed` and `, <n> errored` when they are not zero.
The report is printed in full whether or not every case passes.
It writes no report file, unlike the oracle's `.datactx/evals/*.json`.

### Exit statuses

`model`, `resolve` and `metric` exit as `profile` and `discover` do: 0 on success or an output closed early, 1 on an error, 2 on a usage error, 3 when a statement returned more rows than `--max-rows` allows and 4 when a statement ran past `--statement-timeout-ms`; `metric` also exits 1 on a refusal.
On any of these errors stdout is empty and stderr holds one `error:` line.
`eval engine` exits 0 only when no case failed and none could not be graded, and 1 when one did, after the whole report, as the oracle's `runEval` returns `report.failed + report.errored > 0 ? 1 : 0`; it exits 1 with one `error:` line and an empty stdout when an input cannot be read or parsed, the dataset directory holds no data file or a statement fails, and 2, 3 and 4 as the other commands.
Each command's long help lists its output form and its exit statuses.

### Curation and case files

A verdicts file, a glossary file and a case file that cannot be read, is not valid JSON or does not have the documented shape is an error naming the file, and for a parse error the JSON path at fault, such as `error: verdicts.json: $.overrides[0].confidence: ...`, never an empty curation or an empty suite.
This is stricter than the oracle, which reads each of them with an unchecked cast of `JSON.parse` (`readJson<T>` in `src/adapters/cli/artifacts.ts`, `loadGlossary` and `loadEngineCases` in `src/evals/run-engine.ts`), so a malformed file there gives a later runtime failure or a silently empty input.
Inside a well-formed glossary document, the entries themselves are read with the lenient field rules of the oracle's `parseGlossary`.
An override in a verdicts file that names a table the sources do not have is the same error, naming the file and the JSON path of the table name, such as `error: verdicts.json: $.overrides[0].from.table: ...`, once the tables of the sources are discovered and before any table is profiled.

### Bare table names

The semantic layer names every table by its bare name, as `TableId::name` gives it, exactly as the oracle's strings do: an entity's `table`, the endpoints of relationships, glossary mappings, term targets and the grader's comparisons.
The metric compiler writes tables in the SQL by their bare quoted name, such as `FROM "orders"`, as the oracle does; profiling statements keep the schema-qualified form of ADR 0010.
On embedded DuckDB, the data files are views in the session's default schema, so the bare name resolves to them, and `noetaxis query` runs the printed SQL on the same sources.

### What is not ported

- The oracle's compiler ends with `if (!isReadOnlyQuery(sql)) return fail(...)` (`compile-metric.ts`).
  `isReadOnlyQuery` (`src/core/discovery/sql-safety.ts`) is a keyword scan: it strips `--` and `/* */` comments and splits the text on every `;`, even inside quotes, and requires each piece to start with a read-only keyword.
  The SQL the compiler builds is one SELECT of quoted identifiers and escaped literals, yet the check fails it when a quoted identifier or a string literal holds a `;`: run through tsx in this milestone, it returns false for `"a;b"` as a dimension and for a filter on `'a; drop'`, so the oracle refuses those metrics.
  The branch is not ported, and Rust compiles them, because the scan rejects safe SQL and adds no safety: every connector refuses a statement that is not read-only when the SQL is run, and the DuckDB connector judges it with DuckDB's own parser, for which a `;` inside quotes does not end a statement.
  `intelligence::metric::tests::a_semicolon_inside_an_identifier_or_a_literal_still_compiles` pins the compiled SQL, and `crates/noetaxis-core/tests/duckdb_metric.rs` shows that compiled SQL runs through the DuckDB connector's read-only `execute`.
- YAML rendering of the model, the grounding context of `ask`, the LLM-driven `enrich`, embedding computation and the `.datactx/` cache are out of scope; term resolution fuses vectors with Reciprocal Rank Fusion only as a pure function over vectors a caller supplies, and no command supplies any.
- The oracle tests not ported, each for one of these reasons, are listed in the module documentation of `crates/noetaxis-core/src/intelligence.rs`, under "Oracle tests not ported".

### File order of `eval engine`

`eval engine` reads the top-level regular files of the dataset directory whose extension is `.csv`, `.parquet` or `.json`, compared ASCII case-insensitively, in ascending file-name order, compared as bytes, and passes them to one embedded DuckDB session in that order.
A directory that cannot be read or holds no such file is an error.
The order is fixed by the code, not by the file system, so a run prints the same bytes on every platform.

### CI

No CI job, step or feature combination is added.
The core's new unit tests run in the existing `cargo test -p noetaxis-core --no-default-features` step and in `cargo test --workspace`; the CLI tests of the four commands, the evaluation tests among them, and `crates/noetaxis-core/tests/duckdb_metric.rs` run in `cargo test --workspace` of the `rust` job, the last also in `cargo test -p noetaxis-core --no-default-features --features duckdb` of the `rust-duckdb-only` job; the `parity` job runs the extended parity check.
No job compiles DuckDB more often than before.

## Trade-offs

Printing results instead of writing `.datactx/` keeps every command free of side effects, but each run profiles the sources again, as `profile` and `discover` already do.

Bare table names match every committed input and the oracle, but two tables of the same name in different schemas of one source cannot be told apart, as in ADR 0010.

A strict parser rejects files the oracle would silently accept as empty, so a user with a hand-edited file sees an error where the oracle would have run without the curation.

Sorting the dataset directory may differ from the oracle's order on a platform whose `readdir` does not list names in byte order.

## Limitations

- Only embedded DuckDB over CSV files is a tested target for the four commands, as for `profile` and `discover`.
  On a SQLite database or a PostgreSQL URL, the bare table names of the compiled SQL resolve through that engine's default schema or `search_path`, which is not tested.
- `metric` has no flag for filters.
- No command records a decision, approves a relationship or stores anything; the knowledge status and persistence of later milestones are not here.
- The agent suites and their value-based grading are not ported.

## Reversibility

The output forms are a contract only for the tests and the parity check today, since nothing is published.
Adding a filter flag to `metric`, a `--verdicts` flag to `eval engine` or a report file is additive.
Qualifying table names later would change the model, the compiled SQL and every input format at once, so it belongs with the `.datactx/` migration, which has to decide the names of its files anyway.

## Evidence

- The oracle's code: `src/core/discovery/semantic-model.ts`, `verdicts.ts`, `glossary.ts`, `term-catalog.ts`, `term-search.ts` and `compile-metric.ts` (the final `isReadOnlyQuery` branch), `src/adapters/dataset.ts` (the order of `prepareDataset`), `src/evals/run-engine.ts` (the four graders, `loadGlossary`, `loadEngineCases`), `src/evals/report.ts` (the summary line), `src/adapters/cli/eval.ts` (exit status 1 when a case failed or errored, and a report file), `src/adapters/cli/artifacts.ts` (`readJson<T>`) and `src/engine/duckdb/load.ts` (`readdir` with no sort).
- On this macOS host, Node's `readdirSync`, run in this milestone, listed `evals/dataset` and `evals/dataset-hard` in ascending byte order, for example `inv.csv` before `inv_line.csv`, which is the order `eval engine` uses; that order is not verified on other platforms.
- `cargo tree -p noetaxis-core --no-default-features -e no-dev --depth 1` lists `arrow-array` 60.2.0, `arrow-schema` 60.2.0, `serde`, `serde_json` and `thiserror`: `serde_json`, already pinned in `[workspace.dependencies]`, moved from the core's dev-dependencies to its dependencies to parse curation and case files, and no engine reaches the default build.
- `cargo test -p noetaxis-core --no-default-features` runs 172 unit tests, 125 of them in the `intelligence` module, all passing, with no engine linked.
- The evaluation result, 18/18 on `evals/dataset` and 25/25 on `evals/dataset-hard` with `evals/glossary-hard.json`, with the commands, the commit and the date, is recorded in [engine-eval.md](../migration/engine-eval.md).
- The parity check compares `noetaxis model` with the oracle's live `buildSemanticModel` on `fixtures/data`, `evals/dataset` and `evals/dataset-hard`, with one new intended difference, `model-generated-at`, and `relationship-order` widened to the association order of the model.
