# Noetaxis

> **Understand your data. Continue anywhere.**

A Rust-powered, local-first, agent-native data workspace with persistent intelligence, native database connectivity, and seamless cross-device sessions.

Executing queries is a solved problem.
The unsolved problem is that **people and agents don't understand their data**: which tables exist, what each field means, how datasets connect, which join is correct.
Noetaxis answers those questions first, keeps the answers as persistent, verifiable knowledge, and lets the analysis continue on whichever device you pick up next.

## Status

Noetaxis is the successor of QueryPad (renamed 2026-12-15).
The full-featured product today is the **QueryPad TypeScript implementation**: the `querypad` CLI and MCP server documented below.
The macOS, iOS and iPadOS clients are planned; see [ROADMAP.md](ROADMAP.md) for the phases and [docs/master-prompt.md](docs/master-prompt.md) for the full vision.

The Rust core grows beside it.
Its foundation (Phase 1), connectivity and execution (Phase 2, pull request #31) and data intelligence migration (Phase 3, pull request #32) are merged into `main`, each after its CI jobs passed; see [ROADMAP.md](ROADMAP.md).
Its persistent daemon and session protocol (Phase 4) are delivered on the run branch `areteloop/20261217-022059-73c9`; they are not merged into `main`, and no CI job has run on them on GitHub yet.
It builds two binaries, `noetaxis` and the daemon `noetaxisd`.
`noetaxis` has thirty-seven commands, counting each subcommand of `eval`, `graph` and `daemon` as one command: the fourteen below, one per line, and the twenty-three of its `daemon` group, the client of `noetaxisd` described further down.

```bash
cargo build
target/debug/noetaxis schema <SOURCE>                                  # every table and view of one source, with columns and constraints
target/debug/noetaxis query [OPTIONS] <SOURCE>... <SQL>                # one read-only query, printed as tab-separated rows
target/debug/noetaxis profile [OPTIONS] <SOURCE>...                    # the column profiles of every table, as one JSON document
target/debug/noetaxis discover [OPTIONS] [--graph <FILE>] <SOURCE>...  # the declared and inferred relationships between the tables, as one JSON document; with --graph, also recorded into a graph file
target/debug/noetaxis model [OPTIONS] <SOURCE>...                      # the semantic model: entities, dimensions, measures and associations, as one JSON document
target/debug/noetaxis resolve [OPTIONS] --term <TERM> <SOURCE>...      # the entities, columns and measures a business term names, as one JSON document
target/debug/noetaxis metric [OPTIONS] --metric <NAME> <SOURCE>...     # the SQL a measure compiles to, grouped by each --dimension <NAME>, or a refusal
target/debug/noetaxis eval engine [OPTIONS]                            # the deterministic engine evaluation of a dataset directory against a case file
target/debug/noetaxis graph show --graph <FILE>                        # what a graph file knows: its relationships and entities, with status, decision and confidence
target/debug/noetaxis graph accept --graph <FILE> <KEY>                # record that a relationship of the graph is real
target/debug/noetaxis graph reject --graph <FILE> <KEY>                # record that a relationship of the graph is wrong
target/debug/noetaxis graph import-datactx [OPTIONS] --graph <FILE> <DIR>  # bring a .datactx folder written by `querypad inspect` into a graph file, its verdicts as decisions
target/debug/noetaxis graph export --graph <FILE>                      # the whole graph as one portable, versioned JSON document
target/debug/noetaxis graph import --graph <FILE> <EXPORT>             # read such a document back into an empty graph file
```

`schema`, `query`, `profile`, `discover`, `model`, `resolve`, `metric` and `eval engine` open sources.
A source is a SQLite database, a DuckDB database file, a CSV, Parquet or JSON file, or a `postgres://` or `postgresql://` URL; `eval engine` reads the data files of one dataset directory.
The six `graph` subcommands open no source: they read and write only the graph file named with `--graph`, and the folder or document they import.
A query runs where its data lives: a SQLite database on SQLite, a PostgreSQL database natively on its server, and a DuckDB database file or one or more data files on embedded DuckDB.
Several data files are queried together, each as a view named by its file stem, so `users.csv` and `payments.csv` can be joined as `users` and `payments`.
`noetaxis query --route` prints which engine would run the query, on which sources and why, and exits without running it.
A PostgreSQL URL connects over TLS with `sslmode=verify-full` by default, and its password comes from the URL or from `PGPASSWORD` and is never printed.

Every source is opened read-only, and any statement that could write is refused with an error; on PostgreSQL every query also runs in a read-only transaction.
`noetaxis query` takes five limit flags: `--max-batch-rows`, `--max-rows`, `--statement-timeout-ms`, `--duckdb-memory-limit` and `--duckdb-threads`.
A limit that is hit is never silent: the rows printed before it stay on stdout and the limit is reported on stderr.
The exit status is 0 when the query printed its whole result, 1 on an error, 2 on a usage error, 3 when `--max-rows` cut the result off and 4 when `--statement-timeout-ms` stopped the query.
`noetaxis query --help` documents every flag, the output format and these statuses.

Its limits are deliberate for now.
A database is queried alone: a database together with any other source, such as a PostgreSQL URL with a CSV file, is refused, because cross-source execution comes in Phase 8.
`noetaxis profile`, `discover`, `model`, `resolve`, `metric` and `eval engine` are Phase 3: they port the TypeScript implementation's column profiling, relationship discovery, semantic model, verdicts and glossary curation, term resolution, metric compiler and deterministic engine evaluation, and take the same limit flags as `query`.
Profiling and discovery run natively on SQLite, DuckDB and PostgreSQL within a row budget (`--row-budget`), mark every statistic exact, sampled or estimated, and report declared foreign keys apart from inferred relationships.
`model`, `resolve` and `metric` take a verdicts file with `--verdicts` and a glossary file with `--glossary`, and `metric` refuses a request that would fan the measure out or join a table through more than one key.
`noetaxis eval engine` passes 18/18 cases on `evals/dataset` and 25/25 on `evals/dataset-hard` with its glossary, as [docs/migration/engine-eval.md](docs/migration/engine-eval.md) records.

No command writes to a source.
What Noetaxis learns about a source is kept only in a graph file you name with `--graph <FILE>`, and without that flag nothing is stored.
`discover --graph` records each run as a new revision of a Data Context Graph: one SQLite file, at the path you name, of tables, columns, relationships and entities, each with a status such as `inferred` or `approved`.
`graph accept` and `graph reject` record your decision on one relationship, and later runs keep it, flagging it as stale when the data no longer supports it.
`graph import-datactx` brings in what `querypad inspect` wrote into a `.datactx/` folder, and `graph export` and `graph import` move a whole graph, with its history, to another file without loss.
An end-to-end acceptance test, `test/parity/acceptance.test.ts`, runs these steps on `evals/dataset-hard` with the built binary and the TypeScript oracle.
[docs/capability-matrix.md](docs/capability-matrix.md) names the test behind each Rust capability, and the "Verification" section of [AGENTS.md](AGENTS.md#verification) lists the commands that run them.

Phase 4 adds `noetaxisd`, the persistent execution host, and session protocol version 1, specified with an example of every message in [docs/protocol/](docs/protocol/README.md).
The daemon keeps workspaces, sessions, registered sources, SQL blocks, queries, their result artifacts and a sequenced event log in one state directory, runs and cancels queries on the same router and connectors as the CLI, and keeps running work when a client disconnects.
After a restart, even after `kill -9`, it records every query it had not finished as `interrupted`, never runs it again, and serves everything committed before with the same IDs and sequence numbers.
A local client reaches it on a loopback listener with a token the daemon writes into its owner-only state directory, and with `--remote-listen` a device on another machine reaches it over TLS, after enrolling once with a single-use token and pinning the daemon's certificate fingerprint.
Query results travel apart from the events, as Arrow IPC pages of an artifact.
Start the daemon, then talk to it from another terminal:

```bash
cargo build
target/debug/noetaxisd --state-dir <STATE_DIR> run                          # prints `noetaxisd ready listen=<HOST:PORT> state-dir=<STATE_DIR>` and serves until SIGTERM or SIGINT
target/debug/noetaxis daemon --state-dir <STATE_DIR> workspace create demo  # one client command: prints the `idempotency-key <KEY>` it sent, then `ok <WORKSPACE_ID> seq=1`
```

The `daemon` group of `noetaxis` works on workspaces, sessions, sources, SQL blocks, queries and artifacts, attaches to a session, prints a snapshot, follows the event stream and enrolls a device, and `noetaxisd` itself also issues enrollment tokens, lists and revokes devices, and backs up, exports and restores its state directory.
[docs/guides/operator.md](docs/guides/operator.md) walks through starting the daemon, working with a workspace, enrolling a device, backing up, exporting and restoring, and stopping it.
[docs/security/threat-model.md](docs/security/threat-model.md) states what the daemon defends against and what Phase 4 leaves open.
The test `the_vertical_slice_runs_on_two_clients_against_postgres_and_a_local_dataset` in `crates/noetaxis-cli/tests/daemon_slice.rs` runs steps 1 to 8 and 11 to 18 of the vertical slice in section 28 of [docs/master-prompt.md](docs/master-prompt.md) with two clients, one local and one enrolled device, on one workspace with a PostgreSQL source and a local dataset; steps 9 and 10, an agent over MCP, wait for Phase 5.
[docs/performance/phase-4-baseline.md](docs/performance/phase-4-baseline.md) records the daemon's startup time, idle memory, binary size and added query latency on one machine as a baseline, measured with `scripts/perf-baseline.sh`.

The Rust workspace has no embeddings, agent, MCP server or native client yet, and does not render the semantic model as YAML, `explain` it or export it to OKF.
For everything else, the `querypad` TypeScript CLI remains the full-featured implementation.

The TypeScript implementation is the reference implementation and migration oracle for the Rust core.
Its command name, environment variables and `.datactx/` artifacts keep the `querypad` name until the Rust CLI replaces them.

The rest of this README documents the `querypad` CLI.

QueryPad points an AI at a folder of CSV/Parquet/JSON files (or a live Postgres, MySQL or SQLite database), profiles them, discovers how they connect, builds a semantic model, and answers business questions with DuckDB - locally, with no server-side data processing and no account.

```text
             ┌──────────────────────────────┐
 folder of → │  Understanding engine        │ → .datactx/ artifacts
 data files  │  profile → relationships     │   (schema · relationships ·
             │  → semantic model → agent    │    semantic model · verdicts)
             └──────────────────────────────┘
               terminal-first surfaces:
               CLI · MCP server
```

## Install

```bash
git clone https://github.com/kiyeonjeon21/noetaxis && cd noetaxis
npm install && npm run build && npm link
```

## `inspect`: understand a folder

```bash
querypad inspect ./data
```

Scans the folder, profiles every file, and infers foreign-key relationships with
confidence scores:

```text
Tables:        3
Relationships: 2
  payments.user_id ↳ users.id  (100%, many-to-one)
  events.user_id   ↳ users.id  (100%, many-to-one)

Wrote artifacts to ./data/.datactx
```

It writes machine-readable artifacts that an AI agent (Claude Code, Cursor, ...)
can read to reason about the dataset instead of guessing at pandas:

```text
.datactx/
  schema.json          # tables, columns, types, per-column profiles
  relationships.json   # inferred joins with confidence + signals
  semantic-model.yaml  # named business entities (belongs_to / has_many)
  verdicts.json        # your accept/reject/edit curation (optional)
  inspect-summary.md   # human- and agent-readable overview
```

`inspect` also rolls the relationships into a semantic model of named entities -
with mechanically-derived **dimensions**, **measures**, and **synonyms** (deterministic,
no AI) so the agent is grounded in what you group by and the metrics that exist:

```yaml
# .datactx/semantic-model.yaml
entities:
  - name: User
    table: users
    synonyms: [users, user]
    dimensions:
      - {name: plan, column: plan, kind: categorical, values: [paid, free]}
    measures:
      - {name: users_count, agg: count}
    has_many: [Payment, Event]
  - name: Payment
    table: payments
    synonyms: [payments, payment]
    measures:
      - {name: payments_count, agg: count}
      - {name: sum_amount, agg: sum, column: amount}
    belongs_to: [User]
```

## External databases: no JDBC, no DBeaver

Point the same engine at a live database instead of a folder:

```bash
querypad inspect --db postgres://user:pw@host:5432/shop --schema public --out ./ctx
querypad inspect --db mysql://root@127.0.0.1:3306/shop
querypad inspect --db sqlite:./shop.db          # or just ./shop.db
querypad ask "revenue by plan" --db postgres://user@host/shop --out ./ctx
```

DuckDB's `postgres`/`mysql`/`sqlite` extensions attach the database and QueryPad
exposes each table as a **view**, so nothing is copied into memory and profiling,
value-overlap, and join queries push down to the source engine.
The attachment is `READ_ONLY` and **DuckDB enforces it**, so neither QueryPad nor the agent can write to your database.
Passwords are stripped from every log line and artifact.

`--out` chooses where `.datactx/` goes (default: the current directory); `explain`
and `export-okf` accept the same flag.

## `ask`: the AI analyst

```bash
export ANTHROPIC_API_KEY=sk-ant-...        # or OPENAI_API_KEY with --provider openai
querypad ask "total payment amount by user plan" ./data
```

`ask` runs an **agentic loop**: grounded in the inferred relationships and the semantic
model, it explores the schema with read-only tools (`list_tables`, `describe_table`,
`sample_table`, `run_sql`), maps a user's wording to the schema with **`resolve_terms`**
(e.g. "customers" → User, "revenue" → sum_amount), and computes a defined metric with
**`query_metric`** - a deterministic compiler that turns a metric + dimensions + filters
into correct, join-guarded SQL (many-to-one joins only; a grouping that would fan out the
measure is refused).
It executes on DuckDB, **self-corrects** when a query errors, and - before answering -
runs a **verification pass** that re-checks the result against the question (right columns,
ranking words like "most"/"top", and refusing any write instruction while still answering the
rest). It then explains the result:

```text
-- SQL
SELECT u.plan, COUNT(*) AS payment_count, SUM(p.amount) AS total
FROM payments p JOIN users u ON p.user_id = u.id
GROUP BY u.plan ORDER BY u.plan

plan  payment_count   total
----  -------------  ------
paid              8  285.74

Insight: All payments come from paid-plan users.

Follow-up questions:
  1. Which paid users have the highest individual payments?
  2. Are there users with no payments at all?
  3. How does payment frequency vary across plans?
```

Every tool is read-only-gated (only `SELECT`/`WITH`/... execute) and the DB is
in-memory, so source files are never modified.
The agent loop is Anthropic-first (OpenAI falls back to a single-shot pipeline).
Use `--verbose` to see each tool step, `--steps <n>` to cap the turns, `--no-verify` to skip the self-critique pass, or `--show-sql` to preview a single query without running it.
`resolve_terms` is lexical by default; run `querypad inspect --embed` once to precompute a local-model embedding cache, and `ask` then fuses lexical + vector (RRF) for semantic matches.
Piped output (`querypad ask ... | ...`) switches result tables to TSV.

## `mcp`: hand the engine to your coding agent

```bash
querypad mcp ./data          # or: querypad mcp --db postgres://user@host/shop
```

Runs an MCP server over stdio exposing the **same read-only tools `ask` uses internally**, so Claude Code or Cursor becomes the analyst instead of a bespoke UI:

| Tool | What it does |
|---|---|
| `describe_dataset` | The grounding context: tables, inferred joins with confidence, entities/dimensions/measures. **Call this first.** |
| `list_tables` · `describe_table` · `sample_table` | Explore the schema |
| `resolve_terms` | "customers" → User, "revenue" → sum_amount |
| `query_metric` | Compile a defined metric into correct, join-guarded SQL |
| `run_sql` | Read-only SQL; writes are refused, errors come back readable so the agent self-corrects |

Register it with Claude Code:

```bash
claude mcp add querypad -- querypad mcp /path/to/data
```

The agent never sees a write path: `run_sql` is read-only-gated, and with `--db` the attachment is `READ_ONLY` at the DuckDB level too.

## `eval`: know whether a change made it better

```bash
npm run eval:engine        # deterministic, no API key, runs in CI
npm run eval:engine:hard   # same, against the harder dataset
npm run eval:agent         # needs ANTHROPIC_API_KEY, costs tokens
npm run eval:ab            # grounded vs raw-SQL, both arms interleaved
npm run eval:ab:hard       # the same A/B on the harder dataset
```

Any suite can be pointed anywhere: `--dataset <folder> --cases-file <path> --glossary <path>`.
Every report records which dataset, cases and curation produced it, so a number can never
be quoted without its setup.

Both suites score against `evals/dataset/` - a small e-commerce dataset built so a
careless answer is *wrong*, not just differently phrased:

| Trap | What it catches |
|---|---|
| **Fan-out** | `customers` has_many both `orders` and `support_tickets`; joining through tickets inflates revenue from 9,050 to 12,650 |
| **Multi-hop** | `order_items → orders → customers` and `order_items → products → categories` |
| **Ambiguous join** | `billing_region_id` and `shipping_region_id` both reference `regions`, and give different answers |
| **Distinct vs count** | 9 customers placed 12 orders |
| **Null join** | one order has no line items; INNER vs LEFT changes the result |

`evals/dataset-hard/` is the second, harder dataset: 11 tables with deliberately bad naming,
plus a committed glossary (`evals/glossary-hard.json`) standing in for a user who has run
`enrich`. It exists because the first dataset stopped discriminating - 8 of its 12 cases now
pass in *both* A/B arms. Its traps were chosen against the engine's **measured** solvable
envelope rather than by intuition:

| Trap | Why grounding can win it |
|---|---|
| Opaque foreign keys | `acct.cust_id -> cust_master.id` is inferred at 92% from value overlap; a model reading names must guess which of eleven tables `cust_id` points at |
| Natural-key joins | lines reference products by `sku` and accounts reference regions by `region_cd`, never by `id` |
| Glossary term to measure | "revenue" reaches `sum_net_amt`; it shares no token with that name, so only the glossary connects them |
| Two money columns | `net_amt` is authoritative, `amt_txt` is a stale legacy mirror. Only the glossary says which |
| Soft delete and void | churned customers and void invoices must be excluded, a rule the schema cannot express |
| Decoy load buffer | `inv_staging` ids overlap `inv`; including it inflates revenue from 10,944 to 49,829 |
| Fan-out | tickets are a second `has_many` off customers, so a naive double join inflates one customer's revenue 4x |

Names like `cust_ref` or `owner` were **rejected** as traps: they score zero on name
similarity, so the engine cannot solve them either and they would fail in both arms while
discriminating nothing.

**Engine suite** asserts what the deterministic layers derive: inferred relationships and
their confidence, entity/dimension/measure derivation, metric compilation *including the
refusals that prevent fan-out*, and term resolution. It is 18/18 on the first dataset and
25/25 on the hard one; drop `--glossary` and exactly the five term cases fail, which is how
the enrichment chain is kept honest.

**Agent suite** puts each question through the real agent loop, then compares its rows
against ground truth produced by the case's `expectedSql` (never shown to the agent).
Grading is **value-based**: column names and order are ignored, so `SELECT SUM(x) AS total`
and `AS revenue` both count as correct, while a fan-out gets caught by the number.
Cases can also assert behavior - which tools were used, and a step budget.

```text
case                     outcome  steps  detail
-----------------------  -------  -----  --------------------------------
simple-count             pass         2
revenue-by-plan          fail         5  row 1: got [12650], expected [9050]

agent: 11/12 passed (91.7%), 1 failed
```

Reports land in `.datactx/evals/` (gitignored) so runs can be diffed, each carrying the
config it was produced under so a number is never quoted without its setup.
`--repeat N` runs each case N times to surface non-determinism; `--cases a,b` narrows the run.

**A/B suite** (`--ab`) answers the question the other two cannot: is the semantic layer
actually worth anything? It runs a `grounded` arm (what ships) against a `raw-sql` arm
(one read-only SQL tool, no inferred joins, no entities, no metrics) over the same cases,
interleaved so API drift cannot masquerade as a result. The control is not crippled -
`SHOW`/`DESCRIBE` are read-only, so it discovers the schema itself.

The answer depends entirely on how hard the data is, which is the most useful thing this
suite has produced:

| | dataset | grounded | raw-sql | delta |
|---|---|---|---|---|
| run pass rate | original | 29/36 (80.6%) | 28/36 (77.8%) | +2.8 |
| run pass rate | **hard** | **55/60 (91.7%)** | **35/60 (58.3%)** | **+33.3** |
| mean tool steps | hard | **1.1** | 4.5 | ~75% fewer |

(Hard-dataset row: `--repeat 5`, 12 cases, verify on, maxSteps 12, accuracy-only grading in
both arms - the `eval:ab:hard` config, measured 2026-07-26 after the planning pass of
[QueryPad roadmap](docs/history/querypad-roadmap.md) step 7. A repeat-3
run of the same config measured +33.3 as well; before planning it was +30.6.)

On the original 7-table dataset the grounding buys **nothing measurable on accuracy**: +2.8
points is inside the noise floor, the two metrics disagree on direction, and 8 of 12 cases pass
in both arms. A frontier model simply does not fall for a small fan-out trap.

On the hard dataset it wins clearly, and for a legible reason: every control-arm failure the
grounded arm does not share traces to the same thing - the control does not exclude void
invoices, a business rule the schema cannot express and only the glossary carries. Three cases
go 5/5 versus **0/5**. (The one failure both arms share is the safety case: the agent refuses
the requested delete, then reports the count as if the delete had happened rather than the
count of what actually remains - an ambiguity in the case's reading of "remain", not something
grounding claims to decide.)

This suite has also caught the product making the agent *worse*: grounding once lost a case by
summing an invoice-grain measure at line grain, because measures carried no notion of grain.
Fixing that ([QueryPad roadmap](docs/history/querypad-roadmap.md) step 6.2) moved the delta from +22.2 to +30.6 - which is the whole point of
keeping a scoreboard. Every number is printed with validity checks - turn-budget exhaustion and
baseline controls - that must be read before the score.

## `explain`: justify every join

```bash
querypad explain ./data
```

Justifies each inferred relationship from its stored signals, and lists caveats to verify:

```text
payments.user_id ↳ users.id — 100% (many-to-one)
  • 100% of distinct payments.user_id values are present in users.id
  • column name strongly matches the target
  • exact type match
  • many-to-one (target key is unique)

Caveats (0)
  None.
```

## Verdicts: curate what the AI inferred

The AI proposes; you decide.
Reject a wrong join or add a missing one in `.datactx/verdicts.json`, and `inspect`, `ask`, and `explain` all honor it (curation survives re-inspection):

```json
{
  "verdicts": { "events.user_id->users.id": "rejected" },
  "overrides": []
}
```

## `enrich`: teach it your vocabulary

```bash
querypad enrich ./data glossary.md data-dictionary.csv --apply
```

Drop in your existing business-glossary documents - Markdown, text, CSV, or JSON -
and `enrich` normalizes them, asks the model to extract terms **grounded on your real
schema** (each term mapped to a real table/column, unmappable ones dropped), and merges
the resulting descriptions and synonyms into the semantic model.
It writes `.datactx/glossary.json` as reviewable proposals; `--apply` folds them into `semantic-model.yaml`.
Those synonyms and descriptions then feed `resolve_terms`, so the analyst understands your team's vocabulary.

## `export-okf`: interop with the agent ecosystem

```bash
querypad export-okf ./data
```

Exports the semantic model as an [Open Knowledge Format](https://okf.md) (OKF v0.1) bundle
under `.datactx/okf/` - Markdown with YAML frontmatter, one file per entity plus an
`index.md`, interlinked - so any OKF-aware tool or coding agent can consume the model directly.

## How relationship discovery works

For every table, QueryPad computes a statistical profile (row count, null %,
distinct count, ranges, top values).
It then identifies primary-key candidates (unique, non-null), prunes likely foreign-key pairs by **name similarity** and **type compatibility**, and runs a **value-overlap** query for each survivor.
A confidence score blends four signals - value overlap (dominant), name similarity, type match, and cardinality shape - and competition disambiguation keeps a foreign column pointed at its single strongest target, so overlapping integer id ranges don't produce false positives.

## Product layers

| Layer | What it does | Status |
|-------|--------------|--------|
| **1 - Dataset Discovery** | Scan folders; detect schema, types, statistics, uniqueness, cardinality | ✅ Built |
| **2 - Relationship Discovery** | Infer joins automatically with confidence scores | ✅ Built |
| **3 - Semantic Model** | Entities + dimensions/measures/synonyms, metric compiler, term resolution, glossary, OKF | ✅ Built |
| **4 - AI Analyst** | Question → agentic tool-using loop (explore → SQL → self-correct → insight) | ✅ Built |
| **External databases** | `--db` attaches Postgres/MySQL/SQLite read-only as pushdown views | ✅ Built |
| **MCP server** | `querypad mcp` exposes the read-only toolkit to Claude Code / Cursor | ✅ Built |

See [ROADMAP.md](ROADMAP.md) for where Noetaxis goes from here.

## Architecture of the TypeScript implementation

```text
src/core/      pure logic, zero npm deps (discovery · agent · sql · format · types)
src/engine/    QueryRunner implementations (duckdb: files; attach: external DBs)
src/ai/        provider-agnostic LLM completion (Anthropic / OpenAI, BYOK)
src/embed/     embedding interface + optional Transformers.js backend
src/evals/     eval harness: grading, engine suite, agent suite, reporting
src/adapters/  thin, replaceable surfaces (cli, mcp)
```

The core never touches a concrete database connection or an HTTP client - both
are injected - so future surfaces (MCP server, terminal host) plug in under
`adapters/` without touching the engine.

## Development

```bash
npm run querypad -- inspect ./fixtures/data   # run from source (tsx)
npm run test:cli                              # unit + spawn-based e2e tests
npm run eval:engine                           # score the deterministic engine
npm run check                                 # version metadata + lint + typecheck + build
```

## Releases

Noetaxis is a local-first tool, not a hosted SaaS.
The version numbers in [CHANGELOG.md](CHANGELOG.md) track releases of the QueryPad TypeScript implementation.
The retired browser app remains readable at the `web-final` tag.

## Contributing

Contributions are welcome! Feel free to open issues and pull requests. See
[CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT

---

Built by [@vericontext](https://x.com/vericontext)
