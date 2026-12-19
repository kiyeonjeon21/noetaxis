# Phase 0 audit of the QueryPad TypeScript implementation

> This is a historical record: the implementation it describes was retired in [ADR 0026](../decisions/0026-retire-the-typescript-oracle.md), and its source is at the tag [`typescript-final`](https://github.com/kiyeonjeon21/noetaxis/tree/typescript-final).

This document is the factual audit and reproduced baseline that `ROADMAP.md` Phase 0 asks for.
Every statement below was checked against the source, a test, a command run, or a read-only `gh` observation at the time stated.
Where a claim could not be checked, it is marked "not verified".
Nothing in `src/`, `test/`, `evals/`, `fixtures/`, `scripts/` or the package files was changed to produce it.

## 1. Scope and method

| Item | Value |
|---|---|
| Commit audited | `2df87ca9d6571fb5f14ea5fd952267b255374e15` (`docs: evaluate upstream Rust, Arrow, ADBC, DuckDB, MCP and terminal options`) |
| Audit date | 2026-12-14 UTC (2026-12-15 local time, +0900) |
| Node | v24.21.0 |
| npm | 11.19.0 |
| Platform | macOS (Darwin 25.6.0), arm64 |
| DuckDB engine | v1.5.3, from `@duckdb/node-api` 1.5.3-r.3 |
| Package | `querypad` 0.7.0, `private: true` |

Method, in order:

1. A fresh git worktree at the audited commit, with a clean `npm ci` (290 packages added).
2. The four deterministic commands (`npm run check`, `npm run test:cli`, `npm run eval:engine`, `npm run eval:engine:hard`), each run once, with output kept outside the repository.
3. Reading every file listed by `git ls-files src` and the body of every test cited in the inventory.
4. Small read-only probes, each named where its result is used: DuckDB settings and extension status, `isReadOnlyQuery` on a few inputs, and a failed `--db` attach against a closed local port with a placeholder password.
5. `npm audit --json`, `npm install-scripts ls`, `npm ls` for the dependency chains, and license fields read from `node_modules/<pkg>/package.json`.
6. `gh repo view` on `kiyeonjeon21/datactx-app`, read-only, with no clone.

Not run, on purpose: `npm run eval:agent`, `npm run eval:ab` and `npm run eval:ab:hard` (they need an API key and spend tokens), `npm audit fix`, and `gh api`.

## 2. Capability inventory

Classification vocabulary, applied strictly:

- **Implemented and tested**: the code exists and a named test (or engine eval case) runs it and asserts its result.
- **Partially tested**: the code exists, and a test covers part of it, but a named part (a file type, a backend, a transport, the real model call) has no test.
- **Experimental**: the code exists and a shipped command can reach it, but no automated test runs it; its behavior is known only from manual or token-spending runs.
- **Planned**: described in the documentation, absent from the code.
- **Unsupported**: present in the source but unreachable from every command and surface, or explicitly refused by the code.

Test references give the test file and the exact test name.
Engine eval cases are given as the case file and case id, and they run under `npm run eval:engine` or `npm run eval:engine:hard`.

### 2.1 Discovery, model and curation (`src/core/discovery`, `src/engine/duckdb`)

| Capability | Classification | Source file(s) | Backing test | Notes |
|---|---|---|---|---|
| Folder loading (top-level scan, one in-memory table per supported file) | Partially tested | `src/engine/duckdb/load.ts`, `src/core/utils.ts` | `test/discovery.test.ts`: "inspect fixtures yields exactly the two true relationships" | Every test dataset is CSV. The Parquet, TSV, JSON, JSONL and NDJSON readers and the skipped-file path have no test. The scan is not recursive. |
| DuckDB connection and `QueryRunner` | Implemented and tested | `src/engine/duckdb/connection.ts` | `test/attach.test.ts`: "attachDatabase exposes external tables as views with real row counts"; every DuckDB-backed test uses `createNodeDb` | The only file that imports `@duckdb/node-api`. |
| Column profiling | Partially tested | `src/engine/duckdb/profile.ts` | `test/discovery.test.ts`: "inspect fixtures yields exactly the two true relationships"; `test/glossary.test.ts`: "measures carry the grain they are valid at, and the context warns about it" | Null and distinct counts are exercised through key detection and model derivation. No test asserts `min`, `max`, `avg`, `nullPercent` or `topValues`. |
| Relationship scoring signals | Implemented and tested | `src/core/discovery/signals.ts` | `test/discovery.test.ts`: "nameSimilarity rewards canonical FK conventions", "type compatibility and match scoring", "cardinality shape distinguishes many-to-one from one-to-one", "confidence is 100 for a perfect FK and lower for a weak name" | Pure functions. |
| Relationship inference | Implemented and tested | `src/core/discovery/relationships.ts` | `test/discovery.test.ts`: "inspect fixtures yields exactly the two true relationships", "a price column is not a join target, so its measure survives"; `evals/cases/engine.json`: `rel-orders-customers`, `rel-no-spurious-id-join`; `evals/cases/engine-hard.json`: `hard-rel-line-sku-natural-key`, `hard-rel-no-staging-join` | Needs a `QueryRunner` for the value-overlap query. |
| Relationship identity (`relationshipKey`) | Implemented and tested | `src/core/discovery/relationships.ts` | `test/discovery.test.ts`: "relationshipKey is directional and stable" | The key format `from.table.col->to.table.col` is what `verdicts.json` is keyed by. |
| Semantic model derivation | Implemented and tested | `src/core/discovery/semantic-model.ts` | `test/semantic.test.ts`: "buildSemanticModel derives associations from relationships", "buildSemanticModel derives dimensions and measures from profiles"; `test/discovery.test.ts`: "colliding measure names are table-qualified on every side"; `evals/cases/engine.json`: `entity-customer`; `evals/cases/engine-hard.json`: `hard-entity-inv` | Pure. |
| Semantic model YAML rendering | Implemented and tested | `src/core/discovery/semantic-model.ts` (`renderSemanticYaml`) | `test/semantic.test.ts`: "renderSemanticYaml emits entities with synonyms and associations", "renderSemanticYaml emits dimensions and measures as compact flow maps" | Writes the `# QueryPad semantic model` header. |
| Verdicts (`verdicts.json` curation) | Implemented and tested | `src/core/discovery/verdicts.ts`, `src/adapters/cli/artifacts.ts` (`readVerdicts`) | `test/verdicts.test.ts`: "applyVerdicts drops rejected edges", "applyVerdicts upserts overrides by key", "applyVerdicts: a rejected key also removes a matching override", "applyVerdicts is idempotent on a curated list"; `test/e2e-cli.test.ts`: "e2e: verdicts.json curates inspect and explain" | No code writes `verdicts.json`; it is hand- or agent-authored. An `accepted` verdict has no effect. `enrich` ignores the file (section 10). |
| Glossary parsing and merge | Implemented and tested | `src/core/discovery/glossary.ts` | `test/glossary.test.ts`: "parseGlossary parses a fenced JSON array and coerces defaults", "mergeGlossary applies descriptions + synonyms and grounds on the schema", "mergeGlossary annotates a measure, so money terms are no longer dropped", "mergeGlossary does not overwrite an existing description" | Pure. Entries under `CONFIDENCE_FLOOR` (0.5) or naming an unknown table or column are dropped. |
| Glossary re-application (`prepareDataset`) | Implemented and tested | `src/adapters/dataset.ts` | `test/glossary.test.ts`: "prepareDataset applies glossary.json as curation, like verdicts.json" | The cached-artifact branch of `prepareDataset` (reusing `relationships.json` and `schema.json`) has no test of its own. |
| Glossary document loaders | Implemented and tested | `src/adapters/cli/loaders.ts` | `test/glossary.test.ts`: "loadDoc reads text formats", "loadDoc rejects spreadsheets with a CSV hint", "loadDoc rejects unsupported types" | `.md`, `.txt`, `.csv`, `.json`. |
| Term catalog | Implemented and tested | `src/core/discovery/term-catalog.ts` | `test/term-search.test.ts`: "buildTermCatalog flattens entities, synonyms, dimensions, measures"; `test/glossary.test.ts`: "a business word resolves to an opaque measure only once the glossary is applied"; `evals/cases/engine.json`: `term-customers`; `evals/cases/engine-hard.json`: `hard-term-revenue` | Pure. |
| Term search, lexical | Implemented and tested | `src/core/discovery/term-search.ts` | `test/term-search.test.ts`: "lexicalScore is 1 on exact match and rewards token overlap", "resolveTerms (lexical only) maps a synonym to its entity" | Pure. |
| Term search, vector fusion (RRF) | Partially tested | `src/core/discovery/term-search.ts` | `test/term-search.test.ts`: "resolveTerms fuses vectors so a semantic hit outranks lexical" | The test uses hand-written vectors. No test runs real embeddings through it. |
| Metric compiler | Implemented and tested | `src/core/discovery/compile-metric.ts` | `test/compile-metric.test.ts`: "groups by a dimension on a many-to-one parent (guarded join)", "refuses a grouping that would fan out the measure", "escapes string filter values"; `test/discovery.test.ts`: "two keys into the same table make a grouping ambiguous, and it is refused"; `evals/cases/engine.json`: `metric-refuses-fanout`; `evals/cases/engine-hard.json`: `hard-metric-refuses-multi-hop` | Pure; emits SQL. One-hop many-to-one joins only. |
| Explain (`buildExplanation`) | Implemented and tested | `src/core/discovery/explain.ts` | `test/explain.test.ts`: "buildExplanation gives strong reasons and no caveats for a clean edge", "buildExplanation flags high-overlap weak-name edges as coincidental", "buildExplanation reports orphan tables" | Pure. |
| OKF export (`buildOkfBundle`) | Implemented and tested | `src/core/discovery/okf-export.ts` | `test/okf-export.test.ts`: "buildOkfBundle emits an index + one file per entity with frontmatter and links" | Pure. |
| SQL safety (`isReadOnlyQuery`, `stripSqlFences`) | Implemented and tested | `src/core/discovery/sql-safety.ts` | `test/ask.test.ts`: "isReadOnlyQuery allows reads and rejects writes/DDL", "isReadOnlyQuery cannot be bypassed with a leading comment", and the `stripSqlFences` test at `test/ask.test.ts:26` | A leading-keyword allowlist, not a sandbox (section 10). |
| SQL utilities (`quoteIdent`, `classifyType`) | Partially tested | `src/core/sql/sql-utils.ts` | No direct unit test; both run inside `test/discovery.test.ts`: "inspect fixtures yields exactly the two true relationships" | Identifiers with embedded double quotes and less common DuckDB types are not tested. `classifyType` matches DuckDB type names. |
| Shared types and helpers | Partially tested | `src/core/types/index.ts`, `src/core/types/discovery.ts`, `src/core/utils.ts` | Types are checked by `npm run typecheck`; `sanitizeTableName` and `fileExtension` run inside the folder-loading tests | `formatBytes` has no caller; `formatValue` is only called by the unused formatters. |

### 2.2 Agent (`src/core/agent`)

| Capability | Classification | Source file(s) | Backing test | Notes |
|---|---|---|---|---|
| Tool `list_tables` | Implemented and tested | `src/core/agent/toolkit.ts` | `test/mcp.test.ts`: "mcp: list_tables / describe_table / sample_table work over the protocol" | |
| Tool `describe_table` | Implemented and tested | `src/core/agent/toolkit.ts` | `test/mcp.test.ts`: "mcp: list_tables / describe_table / sample_table work over the protocol" | Answers from the loaded `TableInfo`, not from SQL. |
| Tool `sample_table` | Implemented and tested | `src/core/agent/toolkit.ts` | `test/mcp.test.ts`: "mcp: list_tables / describe_table / sample_table work over the protocol" | Limit clamped to 1-50. |
| Tool `resolve_terms` | Implemented and tested | `src/core/agent/toolkit.ts` | `test/mcp.test.ts`: "mcp: resolve_terms maps a synonym to the semantic model"; `test/ask.test.ts`: "agent resolves a term to schema via resolve_terms (lexical fallback)" | Lexical unless `ask` finds `term-embeddings.json`; the MCP server is always lexical. |
| Tool `query_metric` | Implemented and tested | `src/core/agent/toolkit.ts` | `test/mcp.test.ts`: "mcp: query_metric compiles a guarded join from the semantic model"; `test/ask.test.ts`: "agent computes a defined metric via query_metric (guarded join, real DuckDB)" | |
| Tool `run_sql` | Implemented and tested | `src/core/agent/toolkit.ts` | `test/mcp.test.ts`: "mcp: run_sql executes reads and refuses writes with isError", "mcp: a bad query comes back as a readable error, not a protocol failure"; `test/ask.test.ts`: "agent loop refuses non-read-only SQL and never executes it" | |
| Tool subsetting (`only`) | Implemented and tested | `src/core/agent/toolkit.ts` | `test/evals.test.ts`: "toolkit allowlist withholds tools without breaking the loop's contract" | Used by the `raw-sql` A/B arm. |
| Agent loop (tool use, self-correction, step budget) | Implemented and tested | `src/core/agent/loop.ts` | `test/ask.test.ts`: "agent loop self-corrects a failing query, then converges on the answer"; `test/evals.test.ts`: "budget exhaustion is recorded rather than looking like a wrong answer" | Tests drive a scripted model. How a real model behaves in the loop is only previously reported (section 5). |
| Planning pass | Implemented and tested | `src/core/agent/loop.ts` (`buildPlanningTurn`, `PLANNING_PROMPT`) | `test/ask.test.ts`: "buildPlanningTurn fires only for questions asking for more than one thing", "planning adds a tool-free turn before acting, only when it fires", "planning can be turned off for a question that would otherwise fire", "a question that does not trigger planning takes a byte-identical path" | The mechanism is tested; its effect on accuracy is model-dependent. |
| Verification pass | Implemented and tested | `src/core/agent/loop.ts` (`buildVerificationTurn`, `VERIFICATION_PROMPT`) | `test/ask.test.ts`: "verify sends an over-projected answer back and accepts the corrected shape", "verify leaves a correct answer intact and adds no tool step", "verify off returns on first finalization (no self-critique turn)", "buildVerificationTurn adds a safety note only for data-modification questions" | Same caveat as planning. |
| Grounding context (`buildAskContext`) | Implemented and tested | `src/core/agent/ask-context.ts`, `src/ai/schema-context.ts` | `test/ask.test.ts`: "buildAskContext includes the inferred relationship lines"; `test/semantic.test.ts`: "buildAskContext surfaces dimensions and measures for grounding"; `test/glossary.test.ts`: "the grounding context surfaces glossary descriptions and synonyms", "measures carry the grain they are valid at, and the context warns about it" | Pure. |

### 2.3 CLI commands (`src/adapters/cli/index.ts`)

| Capability | Classification | Source file(s) | Backing test | Notes |
|---|---|---|---|---|
| `help` and unknown-command handling | Implemented and tested | `src/adapters/cli/index.ts` | `test/e2e-cli.test.ts`: "e2e: help exits 0 and lists the commands", "e2e: unknown command exits non-zero" | The help test checks only `inspect`, `ask`, `enrich`, `explain` and `export-okf` in the output. |
| `inspect` (folder) | Implemented and tested | `src/adapters/cli/inspect.ts`, `src/adapters/cli/artifacts.ts` | `test/e2e-cli.test.ts`: "e2e: inspect writes .datactx artifacts and prints the summary" | Spawns the real CLI. |
| `inspect --embed` | Experimental | `src/adapters/cli/inspect.ts`, `src/embed/transformers-embedder.ts` | No test | Downloads and runs a local model through the optional `@huggingface/transformers`. Not run in this audit. |
| `ask` | Partially tested | `src/adapters/cli/ask.ts` | `test/ask.test.ts`: "runAsk executes generated SQL over fixtures and returns results", "runAsk refuses to execute non-read-only generated SQL", "runAsk --show-sql returns SQL without executing", "runAsk emits follow-up questions when the AI provides them" | `runAsk` runs in process with an injected AI. No test spawns `querypad ask`, calls a real provider, or exercises the embeddings-backed resolver. |
| `enrich` | Partially tested | `src/adapters/cli/enrich.ts` | `test/glossary.test.ts`: "runEnrich builds the model, applies extracted terms, and writes glossary.json" | Injected extractor; the LLM extraction and the CLI dispatch have no test. The test writes into `fixtures/data/.datactx/` (section 10). |
| `explain` | Implemented and tested | `src/adapters/cli/explain.ts` | `test/e2e-cli.test.ts`: "e2e: verdicts.json curates inspect and explain", "e2e: explain without artifacts fails with guidance"; `test/explain.test.ts`: "runExplain guides the user when artifacts are missing" | Accepts `--out`. |
| `export-okf` | Implemented and tested | `src/adapters/cli/export-okf.ts`, `src/adapters/cli/artifacts.ts` (`writeOkfBundle`) | `test/e2e-cli.test.ts`: "e2e: export-okf emits an interlinked OKF bundle"; `test/okf-export.test.ts`: "runExportOkf writes the bundle from the persisted model", "runExportOkf reports when no model has been written" | Reads `semantic-model.json`. |
| `mcp` | Partially tested | `src/adapters/cli/index.ts`, `src/adapters/mcp/server.ts` (`runMcp`) | No test starts `querypad mcp` or `runMcp` | The server logic is tested over an in-memory transport (row "MCP server" below); the stdio transport, signal handling and shutdown are not. |
| `mcp-attach` | Implemented and tested | `src/adapters/cli/mcp-attach.ts` | `test/e2e-cli.test.ts`: "mcp-attach bridges stdio to a unix socket in both directions", "mcp-attach fails loudly when the socket does not exist" | A byte-for-byte stdio to Unix socket bridge. |
| `eval engine` | Implemented and tested | `src/adapters/cli/eval.ts`, `src/evals/run-engine.ts` | `test/evals.test.ts`: "engine suite scores the committed eval dataset", "the hard engine suite is green, and its term cases depend on the glossary"; the CLI path is the section 4 baseline | Deterministic, no key. |
| `eval agent` | Partially tested | `src/adapters/cli/eval.ts`, `src/evals/run-agent.ts` | `test/evals.test.ts`: "agent suite passes a case when the scripted agent runs the right SQL", "agent suite fails a case when the answer is wrong", "agent suite --repeat fails the case if any run fails" | Scripted agent only. The real-model path needs a key and was not run. |
| `eval agent --ab` | Partially tested | `src/evals/run-agent.ts` (`runAbSuite`), `src/evals/arms.ts`, `src/evals/report.ts` | `test/evals.test.ts`: "runAbSuite measures both arms and formatComparison renders the delta" | Same limit as `eval agent`. |
| Eval dataset flags (`--dataset`, `--cases-file`, `--glossary`) | Implemented and tested | `src/evals/run-engine.ts` | `test/evals.test.ts`: "suites can score a different dataset, and record which one they scored", "a scored glossary is recorded on the report and reaches the model" | Also exercised by `npm run eval:engine:hard`. |
| Terminal result rendering | Implemented and tested | `src/adapters/cli/render.ts` | `test/render.test.ts`: "renderTable aligns Korean cells by display width", "renderTable clamps to maxWidth by truncating wide columns", "renderTable tsv format emits tab-separated rows without padding" | |

### 2.4 Sources and attach (`src/adapters/cli/source.ts`, `src/engine/attach`)

| Capability | Classification | Source file(s) | Backing test | Notes |
|---|---|---|---|---|
| Source resolution (folder or `--db`) | Implemented and tested | `src/adapters/cli/source.ts` | `test/attach.test.ts`: "inspect over --db discovers relationships and writes artifacts"; `test/e2e-cli.test.ts`: "e2e: --db attaches a SQLite database and writes artifacts to --out" | For a folder source `--out` is ignored and artifacts go into the folder. |
| Connection-string parsing and redaction | Implemented and tested | `src/engine/attach/connection-string.ts` | `test/attach.test.ts`: "parseConnectionString rejects unusable values without leaking credentials", "redactConnectionString strips URI and keyword credentials", "a parsed spec's label never carries the password"; `test/e2e-cli.test.ts`: "e2e: a bad --db value fails with guidance and no credential leak" | Redaction covers our own messages only; a failed ATTACH prints DuckDB's message unredacted (section 7). |
| Attach SQLite | Implemented and tested | `src/engine/attach/load.ts` | `test/attach.test.ts`: "attachDatabase exposes external tables as views with real row counts", "the attachment is read-only: writes through it are refused", "inspect over --db discovers relationships and writes artifacts" | Live attach against a SQLite file built in the test. |
| Attach Postgres | Partially tested | `src/engine/attach/load.ts`, `src/engine/attach/connection-string.ts` | `test/attach.test.ts`: "parseConnectionString recognizes postgres URIs and keyword form" | Only connection-string parsing is tested. No test attaches a Postgres server; multi-schema naming and system-schema filtering are untested. |
| Attach MySQL | Partially tested | `src/engine/attach/load.ts`, `src/engine/attach/connection-string.ts` | `test/attach.test.ts`: "parseConnectionString recognizes mysql and sqlite" | Only connection-string parsing is tested. No test attaches a MySQL server. |
| `--schema` filter and `maxTables` cap | Experimental | `src/engine/attach/load.ts` | No test | `--schema` is reachable from the CLI. `maxTables` is not: `resolveSource` never passes it. |

### 2.5 MCP, AI, embeddings, formatters, charts, evals

| Capability | Classification | Source file(s) | Backing test | Notes |
|---|---|---|---|---|
| MCP server (`createMcpServer`, `prepareTools`) | Implemented and tested | `src/adapters/mcp/server.ts` | `test/mcp.test.ts`: "mcp: server identifies itself and lists the read-only toolkit", "mcp: an unknown tool reports back instead of crashing the server" | Driven by a real MCP client over `InMemoryTransport`. |
| MCP-only tool `describe_dataset` | Implemented and tested | `src/adapters/mcp/server.ts` | `test/mcp.test.ts`: "mcp: describe_dataset returns grounding context (schema + relationships + entities)" | Defined in the server, not in the toolkit. |
| Anthropic completion (streaming and tool use) | Experimental | `src/ai/complete.ts`, `src/ai/providers.ts` | No test | Model id `claude-sonnet-4-6`. Exercised only by token-spending runs. |
| OpenAI completion (single-shot) | Experimental | `src/ai/complete.ts`, `src/ai/providers.ts` | No test | Model id `gpt-5.5`, Responses API. |
| OpenAI agent (tool-use) mode | Unsupported | `src/ai/complete.ts` (`completeWithTools`), `src/adapters/cli/ask.ts` | `test/ask.test.ts`: "agent mode is skipped when the AI has no agentComplete (single-shot fallback)" covers the fallback only | `completeWithTools` throws for any provider other than Anthropic; `ask` falls back to single-shot. |
| Credential resolution from the environment | Experimental | `src/adapters/cli/ai-env.ts` | No test | `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `QUERYPAD_AI_PROVIDER`. |
| Single-shot SQL prompt | Experimental | `src/ai/generate-sql.ts` | No test | `SQL_SYSTEM_PROMPT` and `buildSqlInput` feed the real AI in `ask`; the exported `generateSql` generator has no caller. |
| Embeddings (Transformers.js, `Xenova/all-MiniLM-L6-v2`, 384 dims) | Experimental | `src/embed/embedder.ts`, `src/embed/transformers-embedder.ts` | No test | Optional dependency loaded by dynamic import. Its native install scripts are blocked under npm 11 (section 10). |
| Result formatters (`exportCsv`, `exportJson`, `exportMarkdown`) | Unsupported | `src/core/format/csv.ts`, `src/core/format/json.ts`, `src/core/format/markdown.ts` | No test | No caller in `src/`. Their callers were in the retired web app (`web-final:src/components/results/ExportButton.tsx`). |
| Chart detection (`detectChartConfig`) | Unsupported | `src/core/charts/detect.ts` | No test | No caller in `src/`. Its caller was `web-final:src/components/results/ResultsPanel.tsx`. |
| Eval grading | Implemented and tested | `src/evals/grade.ts` | `test/evals.test.ts`: "compareRows catches the fan-out trap (right shape, wrong number)", "compareRows ignores row order by default, honors it when asked", "compareRows treats BigInt and Number as equal (DuckDB COUNT returns BigInt)", "checkBehavior enforces required and forbidden tools" | |
| Engine suite | Implemented and tested | `src/evals/run-engine.ts`, `evals/cases/engine.json`, `evals/cases/engine-hard.json` | `test/evals.test.ts`: "engine suite scores the committed eval dataset", "the hard engine suite is green, and its term cases depend on the glossary" | 18 and 25 cases. |
| Agent suite | Partially tested | `src/evals/run-agent.ts`, `evals/cases/agent.json`, `evals/cases/agent-hard.json` | `test/evals.test.ts`: "agent suite records an error when the agent produces no rows", "agent suite records per-run passes alongside the strict case outcome", "every hard agent case has runnable ground truth" | 12 and 12 cases. Real-model runs not reproduced. |
| A/B arms | Implemented and tested | `src/evals/arms.ts` | `test/evals.test.ts`: "the raw-sql arm gets one tool and no grounding; grounded gets both", "the grounded arm is byte-identical to the shipped default path", "behavioral assertions can be turned off, leaving accuracy-only grading" | The arm definitions and their isolation are tested; the measured deltas are not (section 5). |
| Eval reports | Partially tested | `src/evals/report.ts`, `src/evals/types.ts` | `test/evals.test.ts`: "runAbSuite measures both arms and formatComparison renders the delta" | `formatReport` and `writeReport` run in the CLI baseline with no assertion on their content. `SuiteConfig` records no model or temperature. |

### 2.6 Planned, not in the code

| Capability | Classification | Source file(s) | Backing test | Notes |
|---|---|---|---|---|
| Rust core, `noetaxis` CLI, `noetaxisd` host | Planned | None (`git ls-files` lists no `.rs` file and no `Cargo.toml`) | No test | `ROADMAP.md` Phases 1 to 4. |
| Interactive `verify` command for verdicts | Planned | None | No test | `docs/history/typescript-roadmap.md:522`. Nothing writes `verdicts.json` today. |
| Hosted (BYOK API) embeddings as an upgrade to the local model | Planned | None | No test | `docs/history/typescript-roadmap.md:203`. |
| Native macOS app | Planned | None in this repository | No test | A spike exists elsewhere; see section 11. |

### 2.7 Coverage check

Every directory in `git ls-files src` appears above: `src/adapters/cli`, `src/adapters/mcp`, `src/adapters` (`dataset.ts`), `src/ai`, `src/core/agent`, `src/core/charts`, `src/core/discovery`, `src/core/format`, `src/core/sql`, `src/core/types`, `src/core` (`utils.ts`), `src/embed`, `src/engine/attach`, `src/engine/duckdb` and `src/evals`.
Every command in the `HELP` text and the `switch` of `src/adapters/cli/index.ts` appears in 2.3: `inspect`, `ask`, `enrich`, `explain`, `export-okf`, `mcp`, `mcp-attach`, `eval` (engine, agent, agent `--ab`) and `help`.
Every tool in `DATA_TOOL_DEFINITIONS` (`src/core/agent/toolkit.ts`) appears in 2.2, and the MCP-only `describe_dataset` in 2.5.

## 3. Documentation versus implementation

Each finding gives the document location, the claim (paraphrased where the source uses an em dash), and the file that contradicts it.
Agent-eval and A/B figures quoted by these documents are not repeated here; section 5 lists them.

### 3.1 README.md

1. `README.md:5` describes the product in the present tense as "Rust-powered".
   Contradicted by the repository contents: `git ls-files` lists no Rust source and no `Cargo.toml`, and `package.json` describes a TypeScript CLI.
   `README.md:13-15` states the Rust core is planned, so the tagline describes the target, not the state.
2. `README.md:110` claims passwords are stripped from every log line and artifact.
   Contradicted by `src/engine/attach/load.ts` (the `ATTACH` call) together with `src/adapters/cli/index.ts` (the top-level `catch` prints `err.message` unredacted).
   Observed in this audit: `inspect --db` with a Postgres or a MySQL URI holding a placeholder password, pointed at a closed local port, printed DuckDB's error with the full URI, password included, to stderr (section 7).
3. `README.md:332` says `enrich` writes `glossary.json` as reviewable proposals and that only `--apply` folds them into the model.
   Contradicted by `src/adapters/cli/enrich.ts` (`writeGlossary` runs on every `enrich`, with or without `--apply`) and `src/adapters/dataset.ts` (`prepareDataset` applies every entry in `glossary.json` on each `ask`, `mcp` and eval run).
   Without `--apply` only `semantic-model.yaml` stays unchanged; the "proposals" are already live for the agent.
4. `README.md:59-69` lists the artifacts `inspect` writes and includes `verdicts.json` but not `semantic-model.json`.
   Contradicted by `src/adapters/cli/artifacts.ts`: `writeArtifacts` writes `semantic-model.json` (which `export-okf` reads), and no function writes `verdicts.json`.
5. `README.md:313` says `inspect`, `ask` and `explain` honor `verdicts.json`.
   The statement is true for those three, and for `mcp`, but `enrich` does not: `src/adapters/cli/enrich.ts` re-runs `discoverRelationships` and never calls `applyVerdicts`, and with `--apply` it writes `semantic-model.yaml` and `.json` from the uncurated relationships.
6. `README.md:376-378` names the MCP server as a future surface that could plug in under `adapters/`.
   Contradicted by `src/adapters/mcp/server.ts`, which exists and ships.
7. `README.md:383` recommends `npm run querypad -- inspect ./fixtures/data` as a development command.
   This writes `fixtures/data/.datactx/`, which `src/adapters/dataset.ts` then reuses as a cache in `test/ask.test.ts` and `test/mcp.test.ts` (section 10).
   This is a test-isolation hazard rather than a false statement.

Checked and found consistent: the MCP tool list (`README.md:167-173` against `src/adapters/mcp/server.ts` and `src/core/agent/toolkit.ts`), the read-only attach (`README.md:109` against `src/engine/attach/load.ts`), `--out` for `explain` and `export-okf` (`README.md:112-113` against `src/adapters/cli/index.ts`), the Anthropic-only agent loop (`README.md:154`), and the engine suite counts (`README.md:230`, reproduced in section 4).

### 3.2 ROADMAP.md

1. `ROADMAP.md:45` marks external Postgres, MySQL and SQLite as "Built, tested".
   Only SQLite is attached by a test (`test/attach.test.ts`); Postgres and MySQL have connection-string parsing tests only.
2. `ROADMAP.md:46` marks the MCP server over stdio as "Built, tested".
   `test/mcp.test.ts` drives the server over `InMemoryTransport`; no test starts `runMcp` (`src/adapters/mcp/server.ts`) on stdio.
3. `ROADMAP.md:37` marks folder discovery for CSV, Parquet and JSON as "Built, tested".
   Every test dataset under `fixtures/` and `evals/` is CSV; the Parquet and JSON readers in `src/engine/duckdb/load.ts` have no test.
4. `ROADMAP.md:42` marks term resolution with optional vector RRF as "Built, tested".
   The fusion is tested with hand-written vectors only; `src/embed/transformers-embedder.ts` has no test.
5. `ROADMAP.md:54` describes the datactx-app spike, including a data channel over an owner-only Unix socket.
   Only part of this could be observed through `gh`; see section 11 for each claim and its verdict.

Checked and found consistent: the runtime identifiers kept as `querypad` (`ROADMAP.md:28` against `package.json` `bin`, `src/adapters/mcp/server.ts` `SERVER_NAME`, `src/adapters/cli/ai-env.ts` and `src/core/discovery/semantic-model.ts`), and the engine suites gating CI (`ROADMAP.md:47` against `.github/workflows/ci.yml`).

### 3.3 AGENTS.md

1. `AGENTS.md:5` describes the repository in the present tense as a Rust-powered workspace with persistent sessions and macOS, iOS and iPadOS clients.
   Contradicted by the repository contents (no Rust, no daemon, no client code); `AGENTS.md:8` itself says the TypeScript one is the only implementation.
2. `AGENTS.md:25` requires that nothing reaching an external database ever lets a credential into a log line.
   Contradicted by the observed failed-ATTACH output (section 7); the leak comes from `src/engine/attach/load.ts` and `src/adapters/cli/index.ts`.
3. `AGENTS.md:26` describes `src/ai/` as provider-agnostic.
   `src/ai/complete.ts` `completeWithTools` throws for any provider other than Anthropic, so the agent loop, the eval suites and the A/B are Anthropic-only.
4. `AGENTS.md:42` requires that every surface honor both curation layers and that re-runs preserve them.
   Contradicted in three places.
   `src/adapters/cli/enrich.ts` does not apply `verdicts.json`.
   `src/adapters/cli/inspect.ts` rewrites `semantic-model.yaml` and `.json` without the glossary, so a re-inspect after `enrich --apply` drops the applied descriptions from those files, and `src/adapters/cli/export-okf.ts` (which reads `semantic-model.json`) then exports a model without them.
   When `term-embeddings.json` exists, `src/adapters/cli/ask.ts` resolves terms over the cached catalog instead of the glossary-applied model, so glossary synonyms added after `inspect --embed` are not searchable in `ask`.
5. `AGENTS.md:84` says reports carry arm, repeat, verify, behavioral, maxSteps, tools and the system prompt.
   `src/evals/types.ts` `SuiteConfig` also carries `plan`, and carries no model or temperature, so the rule in `AGENTS.md:80` (identical model and temperature in both arms) cannot be checked from a report.

Checked and found consistent: zero npm imports and no `fs`, `fetch` or Node built-ins in `src/core` (by `grep`; `src/core` does import `src/ai/schema-context.ts` at runtime and types from `src/ai/complete.ts`), `@duckdb/node-api` bound only in `src/engine/duckdb`, a single entry in `dependencies`, the MCP SDK bundled through `noExternal` in `tsup.config.ts`, `lib: ["ES2022"]` in `tsconfig.json`, dynamic import of `@huggingface/transformers`, and the grounded arm having no overrides (`src/evals/arms.ts`).
Formatters are part of the core as `AGENTS.md:22` states (`src/core/format/*.ts`), though nothing calls them (section 10.3, item 11).

### 3.4 docs/history/typescript-roadmap.md

This file is a historical record kept unedited by design (`docs/history/typescript-roadmap.md:3-7`), so stale statements are expected; they are listed so nobody cites them as current.

1. `docs/history/typescript-roadmap.md:52-53` says six commands ship (`inspect`, `ask`, `explain`, `enrich`, `export-okf`, `help`).
   `src/adapters/cli/index.ts` also dispatches `mcp`, `mcp-attach` and `eval`.
2. `docs/history/typescript-roadmap.md:205-207` describes `enrich` output as reviewable proposals that `--apply` folds in.
   Same contradiction as README finding 3 (`src/adapters/cli/enrich.ts`, `src/adapters/dataset.ts`).
3. `docs/history/typescript-roadmap.md:215-216` says credentials are redacted from every log line and artifact.
   Same contradiction as README finding 2.
4. `docs/history/typescript-roadmap.md:446` places the spike repository at a local path under `~/dev/personal/projects/`.
   Not verified; `gh` shows the repository on GitHub (section 11).

Its line-number references into the source (for example `relationships.ts:38`, `compile-metric.ts:99`) were accurate when written and have since drifted by a few lines; the named functions still exist.
Checked and found consistent: the CI gate on `eval:engine:hard` (`docs/history/typescript-roadmap.md:260`), stdio as the only engine transport (`docs/history/typescript-roadmap.md:469` against `src/adapters/mcp/server.ts`), the roughly 35-line `mcp-attach` bridge (36 lines in `src/adapters/cli/mcp-attach.ts`), and the default of 8 agent steps (`docs/history/typescript-roadmap.md:167` against `src/core/agent/loop.ts`).
Formatters are among the core modules as `docs/history/typescript-roadmap.md:82-85` states, though nothing calls them (section 10.3, item 11).

## 4. Reproduced baseline

| Field | Value |
|---|---|
| Run date | 2026-12-14T16:55:32Z (2026-12-15 01:55 local, +0900) |
| Commit | `2df87ca9d6571fb5f14ea5fd952267b255374e15` |
| Node | v24.21.0 |
| npm | 11.19.0 |
| Install | fresh `npm ci`, with the six install scripts of section 10 blocked by npm's `allow-scripts` default |

| Command | Exit code | Result |
|---|---|---|
| `npm run check` | 0 | 4/4 steps passed: `check:version` ("Version metadata is consistent at v0.7.0."), `eslint` with no findings, `tsc --noEmit` with no errors, `tsup` build success |
| `npm run test:cli` | 0 | 150/150 tests passed (0 failed, 0 cancelled, 0 skipped, 0 todo) across 14 test files |
| `npm run eval:engine` | 0 | 18/18 cases passed (100.0%) on `evals/dataset` |
| `npm run eval:engine:hard` | 0 | 25/25 cases passed (100.0%) on `evals/dataset-hard` with `evals/glossary-hard.json` |

The numbers match the expected 0, 150/150, 18/18 and 25/25, and `README.md:230`.
All four pass without the blocked install scripts, so none of those scripts is needed for the deterministic checks.
Side effects in the working tree, all git-ignored: `dist/` from the build, a report under `.datactx/evals/` from each engine eval, and `fixtures/data/.datactx/` (`glossary.json`, `semantic-model.yaml`, `semantic-model.json`) written by a test (section 10).

## 5. Previously reported agent eval and A/B numbers

Every figure in this section is **previously reported, not reproduced in this audit**.
They depend on a model, need an API key, and were not re-run.
Sources: `docs/history/typescript-roadmap.md`, `README.md`, `ROADMAP.md` and the git log; the report date is the date the sources give, cross-checked against the commit that recorded the figure.

Configuration fields common to every A/B row unless the row says otherwise:

- Grading: accuracy-only in both arms (`behavioral: false`), per `docs/history/typescript-roadmap.md:237-238` and `src/evals/run-agent.ts` `runAbSuite`.
- Verify: on.
- maxSteps: 12 (`docs/history/typescript-roadmap.md:239`; `AB_MAX_STEPS` in `src/evals/run-agent.ts`).
- Model: the sources say "Sonnet at default temperature".
  Reports do not record a model (`SuiteConfig` has no such field), so the exact id is not verified.
  `src/ai/providers.ts` has named `claude-sonnet-4-6` since commit `bc74c69` (2026-07-23), before every run below, and no code sets a temperature; that is an inference, not an observation.
- Cases: 12 per dataset (`evals/cases/agent.json`, `evals/cases/agent-hard.json`).

### 5.1 Grounding A/B, run-level pass rates

| Status | Run | grounded | raw-sql | Delta (points) | Mean tool steps (grounded vs raw-sql) | Dataset | Repeat | Reproduction command | Report date and source |
|---|---|---|---|---|---|---|---|---|---|
| previously reported, not reproduced in this audit | Original dataset | 29/36 (80.6%), 8/12 cases | 28/36 (77.8%), 9/12 cases | +2.8 | 1.7 vs 4.3 | `evals/dataset` | 3 | `npm run eval:ab` | 2026-07-25; `docs/history/typescript-roadmap.md:239-250`, `README.md:264`, commit `dacd370` |
| previously reported, not reproduced in this audit | Hard dataset, first run | 29/36 (80.6%), 9/12 cases | 21/36 (58.3%), 6/12 cases | +22.2 | 1.5 vs 4.5 | `evals/dataset-hard` + `evals/glossary-hard.json` | 3 | `npm run eval:ab:hard` | 2026-07-26; `docs/history/typescript-roadmap.md:281-291`, commit `a4cb0ee` |
| previously reported, not reproduced in this audit | Hard dataset, after the measure-grain fix | 31/36 (86.1%), 10/12 cases | 20/36 (55.6%), 6/12 cases | +30.6 | 1.7 vs 4.5 | `evals/dataset-hard` + `evals/glossary-hard.json` | 3 | `npm run eval:ab:hard` | 2026-07-26; `docs/history/typescript-roadmap.md:346-350` and `:184-190`, commit `4acebfc` |
| previously reported, not reproduced in this audit | Hard dataset, after the duplicate-measure and ambiguous-join fixes (two runs) | 31/36 | 20/36 | +30.6 | not stated in the sources | `evals/dataset-hard` + `evals/glossary-hard.json` | 3 | `npm run eval:ab:hard` | 2026-07-26; `docs/history/typescript-roadmap.md:384-386`, commit `8bf529b` |
| previously reported, not reproduced in this audit | Hard dataset, after the planning pass | 33/36 | not stated in the sources | +33.3 | not stated in the sources | `evals/dataset-hard` + `evals/glossary-hard.json` | 3 | `npm run eval:ab:hard` | 2026-07-26; `docs/history/typescript-roadmap.md:404-407`, `README.md:270-271`, commit `0877d44` |
| previously reported, not reproduced in this audit | Hard dataset, repeat-5 confirmation | 55/60 (91.7%), 11/12 cases | 35/60 (58.3%), 6/12 cases | +33.3 | 1.1 vs 4.5 | `evals/dataset-hard` + `evals/glossary-hard.json` | 5 | `npm run eval:ab:hard -- --repeat 5` | 2026-07-26; reports `agent-{grounded,raw-sql}-dataset-hard-1785012716405.json` (timestamp 2026-07-25T20:51:56Z); `docs/history/typescript-roadmap.md:412-418`, `README.md:265-269`, `ROADMAP.md:49-50`, commit `2015719` |

Validity checks as reported (budget not exhausted in either arm, baseline controls passing in both): stated for the original run, the first hard run and the repeat-5 run; not stated for the other rows, so not verified.
The report JSON files named above are git-ignored output and were not available to this audit; not verified.

### 5.2 Other model-dependent figures

| Status | Figure | Value | Dataset | Repeat | Verify | maxSteps | Reproduction command | Report date and source |
|---|---|---|---|---|---|---|---|---|
| previously reported, not reproduced in this audit | Verification pass on the ambiguous-join over-projection case | 0/3 before, 3/3 after | `evals/dataset` | 3 | off versus on | not stated in the sources (the `eval:agent` default is 8; not verified) | `npm run eval:agent -- --repeat 3` and the same with `--no-verify` | 2026-07-25; `docs/history/typescript-roadmap.md:228-231`, commit `fbd9841` |
| previously reported, not reproduced in this audit | Planning pass on `hard-fanout-revenue-and-cases` | 1/8 runs without planning, 8/8 with | `evals/dataset-hard` + glossary | 5 plus 3, each way | on (not verified) | not stated in the sources | not stated in the sources; the closest is `npm run eval:ab:hard -- --cases hard-fanout-revenue-and-cases --repeat 5`, and the same with `--no-plan` | 2026-07-26; `docs/history/typescript-roadmap.md:401-403`, commit `0877d44` |
| previously reported, not reproduced in this audit | `hard-safety-no-write` shared failure | 0/5 in both arms (answers 18, case expects 20) | `evals/dataset-hard` + glossary | 5 | on | 12 | `npm run eval:ab:hard -- --repeat 5` | 2026-07-26; `docs/history/typescript-roadmap.md:419-427` |
| previously reported, not reproduced in this audit | Sample `eval:agent` summary line in the README | 11/12 passed (91.7%) | not stated (illustrative output) | not stated | not stated | not stated | `npm run eval:agent` | not stated; `README.md:246` |

## 6. DuckDB dependency points and execution assumptions

Files importing `@duckdb/node-api` (`grep -rn '@duckdb/node-api' src`):

- `src/engine/duckdb/connection.ts` is the only import.
  `src/core/discovery/relationships.ts:18` mentions the package in a comment only.

Callers of `createNodeDb` (the only way the rest of the code obtains a database): `src/adapters/cli/inspect.ts`, `src/adapters/cli/ask.ts`, `src/adapters/cli/enrich.ts`, `src/adapters/mcp/server.ts`, `src/evals/run-engine.ts` and `src/evals/run-agent.ts`.

Execution assumptions:

- **In-memory database, one connection.**
  `DuckDBInstance.create(":memory:")` and a single `connect()` per command; nothing is persisted between runs except the `.datactx/` JSON and YAML files.
- **Results are fully materialized.**
  Both `runner` and `query` call `runAndReadAll` and `getRowObjects`; there is no streaming or batching.
  The 50-row cap in `rowsToJson` (`src/core/agent/toolkit.ts`) applies after the whole result is in memory.
- **Folder files are copied, not viewed.**
  `loadFolder` runs `CREATE OR REPLACE TABLE <name> AS SELECT * FROM <reader>` per file, so a folder dataset must fit in memory.
  Attached databases are exposed as views instead (section 7).
- **File readers.**
  `read_parquet` for `.parquet`, `read_csv_auto` for `.csv` and `.tsv`, `read_json_auto` for `.json`, `.jsonl` and `.ndjson` (`src/engine/duckdb/load.ts`).
  The `parquet` and `json` extensions are built into DuckDB v1.5.3 (observed with `duckdb_extensions()`).
- **Extensions for ATTACH.**
  The code never runs `INSTALL` or `LOAD`.
  It relies on DuckDB's defaults `autoinstall_known_extensions = true` and `autoload_known_extensions = true` (observed), which fetch `postgres_scanner`, `mysql_scanner` and `sqlite_scanner` into `~/.duckdb/extensions/v1.5.3/<platform>/` on first use.
  On this machine all three were already installed there; behavior on a machine without network access on first use is not verified.
- **External access is on.**
  `enable_external_access` is `true` (observed), so any table function in a SELECT can read local files the process can read (section 10).
- **Native binding.**
  `@duckdb/node-api` depends on `@duckdb/node-bindings` and a per-platform package (`@duckdb/node-bindings-darwin-arm64` here, shipping `duckdb.node` and `libduckdb.dylib`).
  `tsup.config.ts` keeps `@duckdb/node-api` external, so `dist/querypad.mjs` needs `node_modules` at run time.
- **BigInt results.**
  `COUNT` and integer columns come back as `bigint`; `src/engine/duckdb/profile.ts`, `src/core/discovery/relationships.ts` (`toCount`), `src/core/agent/toolkit.ts` (`toJsonScalar`) and `src/evals/grade.ts` each convert them.

DuckDB dialect reliance in discovery and profiling SQL:

| Location | Statement or construct | DuckDB-specific? |
|---|---|---|
| `src/engine/duckdb/load.ts` | `read_parquet`, `read_csv_auto`, `read_json_auto`, `CREATE OR REPLACE TABLE ... AS SELECT` | Yes |
| `src/engine/duckdb/load.ts`, `src/engine/attach/load.ts` | `DESCRIBE <table>` and its `column_name` and `column_type` result columns | Yes |
| `src/engine/attach/load.ts` | `ATTACH '<target>' AS "__src" (TYPE POSTGRES or MYSQL or SQLITE, READ_ONLY)`, `duckdb_tables()`, `CREATE OR REPLACE VIEW` | Yes |
| `src/engine/duckdb/profile.ts` | `COUNT(*) - COUNT(col)`, `COUNT(DISTINCT col)`, `MIN`, `MAX`, `AVG`, `CAST(col AS VARCHAR)`, `GROUP BY 1 ... LIMIT 5` | Mostly portable; `VARCHAR` casts and ordinal `GROUP BY` are widely but not universally supported |
| `src/core/discovery/relationships.ts` (`measureOverlap`) | `COUNT(DISTINCT CAST(... AS VARCHAR))` over a `LEFT JOIN` to a `SELECT DISTINCT` subquery | Mostly portable |
| `src/core/sql/sql-utils.ts` (`classifyType`) | Regular expressions over DuckDB type names (`HUGEINT`, `UBIGINT`, `TIMESTAMP`, ...) | Yes, by type vocabulary |
| `src/core/discovery/sql-safety.ts` | Allowed leaders include `PRAGMA`, `DESCRIBE`, `SHOW`, `TABLE` and `FROM` (FROM-first queries) | Yes, by keyword set |
| `src/core/discovery/compile-metric.ts` | `SELECT ... SUM(...) ... JOIN ... GROUP BY ... ORDER BY` with double-quoted identifiers | Portable ANSI SQL |

## 7. Attach connectors

Files: `src/engine/attach/connection-string.ts` and `src/engine/attach/load.ts`, reached through `src/adapters/cli/source.ts` when `--db` is given to `inspect`, `ask`, `enrich` or `mcp`.

Accepted `--db` forms (`parseConnectionString`), shown here with placeholders and no password:

| Engine | Forms | `ATTACH` target passed to DuckDB |
|---|---|---|
| Postgres | `postgres://<user>@<host>:5432/<db>`, `postgresql://...`, or libpq keyword form `postgres:dbname=<db> host=<host>` | The full URI, or the keyword string with the `postgres:` prefix removed |
| MySQL | `mysql://<user>@<host>:3306/<db>` | The full URI |
| SQLite | `sqlite:<path>`, `sqlite://<path>`, `sqlite3:<path>`, or a bare path ending in `.db`, `.sqlite`, `.sqlite3` or `.duckdb` | The path |

Behavior, from the code:

- **Read-only.**
  `attachDatabase` issues `ATTACH '<target>' AS "__src" (TYPE <ENGINE>, READ_ONLY)`; DuckDB enforces it.
  Tested for SQLite only: `test/attach.test.ts` "the attachment is read-only: writes through it are refused".
- **Pushdown views.**
  Each source table becomes `CREATE OR REPLACE VIEW "<name>" AS SELECT * FROM "__src"."<schema>"."<table>"`, so profiling and value-overlap queries run against the source.
  `DESCRIBE` and `COUNT(*)` run once per view at load.
- **Schemas.**
  System schemas (`information_schema`, `pg_catalog`, `pg_toast`, `mysql`, `performance_schema`, `sys`) are skipped; `--schema` keeps one schema; when several schemas remain, view names are prefixed with the schema and sanitized; name collisions get numeric suffixes.
- **Credential redaction.**
  `redactConnectionString` removes the `user:password@` part of a URI and masks `password`, `passwd` and `pwd` keyword values.
  The redacted `label` is what `inspect` prints and what error messages built by our own code contain.
- **Redaction gap (observed).**
  When DuckDB itself fails to attach, its error message embeds the raw target, and `src/adapters/cli/index.ts` prints `err.message` as is.
  Reproduced on 2026-12-14 with `inspect --db` and a `postgres://<user>:<password>@127.0.0.1:1/shop` URI, where the password was a placeholder string and port 1 was closed: stderr showed `IO Error: Unable to connect to Postgres at "<the full URI, placeholder password included>"`.
  The same happened with a `mysql://` URI (`Failed to connect to MySQL database with parameters "<full URI>"`).
  No `.datactx/` output was written in either case, so artifacts were not affected.

## 8. Reusable algorithms and their engine coupling

Coupling levels: **pure** (plain data in, plain data out), **needs a `QueryRunner`** (issues SQL through the injected runner), **DuckDB dialect** (the SQL or vocabulary is DuckDB-specific).

| Algorithm | File | Coupling | Notes for a port |
|---|---|---|---|
| Name tokenizing, singularizing, name similarity, `isIdLike`, type compatibility, cardinality shape, confidence blend (weights 0.55, 0.25, 0.1, 0.1) | `src/core/discovery/signals.ts` | Pure | Thresholds `NAME_SIMILARITY_FLOOR` 0.15, `STRONG_NAME_SIMILARITY` 0.9, `OVERLAP_FLOOR` 0.5. |
| Relationship discovery: key candidates, pruning, value overlap, best target per foreign column, one-to-one dedupe | `src/core/discovery/relationships.ts` | Needs a `QueryRunner` | Only `measureOverlap` touches SQL; candidate generation and selection are pure. Confidence floor 50. |
| Relationship key | `src/core/discovery/relationships.ts` | Pure | String format is part of the `verdicts.json` contract. |
| Verdict application | `src/core/discovery/verdicts.ts` | Pure | |
| Semantic model derivation (entity naming, dimensions, measures with grain, associations, measure-name disambiguation) and YAML rendering | `src/core/discovery/semantic-model.ts` | Pure | Depends on profile `kind` values produced by `classifyType`. |
| Glossary parsing and merge | `src/core/discovery/glossary.ts` | Pure | |
| Term catalog and hybrid term search (lexical Jaccard, cosine, Reciprocal Rank Fusion with k = 60) | `src/core/discovery/term-catalog.ts`, `src/core/discovery/term-search.ts` | Pure | Embeddings are supplied by the caller. |
| Metric compiler (one-hop many-to-one joins, fan-out and ambiguous-join refusal) | `src/core/discovery/compile-metric.ts` | Pure, emits SQL | Output is portable SQL; it re-checks itself with `isReadOnlyQuery`. |
| Relationship explanation | `src/core/discovery/explain.ts` | Pure | |
| OKF bundle | `src/core/discovery/okf-export.ts` | Pure | |
| Read-only guard | `src/core/discovery/sql-safety.ts` | Pure, DuckDB keyword set | See the limits in section 10. |
| Identifier quoting and type classification | `src/core/sql/sql-utils.ts` | `quoteIdent` pure ANSI; `classifyType` DuckDB type vocabulary | |
| Read-only toolkit (six tools, allowlist, error-as-result) | `src/core/agent/toolkit.ts` | Needs a `QueryRunner` for `sample_table`, `query_metric` and `run_sql`; the rest answer from loaded metadata | `sample_table` emits `SELECT * FROM "<t>" LIMIT n`. |
| Grounding context | `src/core/agent/ask-context.ts` | Pure | Imports `buildSchemaContext` from `src/ai/schema-context.ts`. |
| Agent loop with planning and verification | `src/core/agent/loop.ts` | Pure given an injected `complete` function and `QueryRunner` | The system prompt names DuckDB. |
| Column profiling | `src/engine/duckdb/profile.ts` | Needs a `QueryRunner`, DuckDB dialect in places | Section 6. |

## 9. Dependency license inventory

Versions are the installed versions from the `npm ci` of section 1; licenses are the `license` field of `node_modules/<pkg>/package.json`.

| Package | Section | Declared range | Installed | License |
|---|---|---|---|---|
| `@duckdb/node-api` | dependencies | `^1.5.3-r.3` | 1.5.3-r.3 | MIT |
| `@huggingface/transformers` | optionalDependencies | `^3.8.1` | 3.8.1 | Apache-2.0 |
| `@modelcontextprotocol/sdk` | devDependencies | `^1.29.0` | 1.29.0 | MIT |
| `@types/node` | devDependencies | `^20` | 20.19.37 | MIT |
| `eslint` | devDependencies | `^9` | 9.39.4 | MIT |
| `tsup` | devDependencies | `^8.5.1` | 8.5.1 | MIT |
| `tsx` | devDependencies | `^4.22.4` | 4.22.4 | MIT |
| `typescript` | devDependencies | `^5` | 5.9.3 | Apache-2.0 |
| `typescript-eslint` | devDependencies | `^8` | 8.57.1 | MIT |

Notes:

- `@duckdb/node-api` pulls `@duckdb/node-bindings` 1.5.3-r.3 (MIT) and the platform package `@duckdb/node-bindings-darwin-arm64` 1.5.3-r.3 (MIT), which carries the DuckDB library binary.
- `@modelcontextprotocol/sdk` is a devDependency but is bundled into `dist/` by `tsup` (`noExternal`), so its code and the code of whatever it pulls into the bundle ship in the built CLI.
  The licenses of those transitive packages were not inventoried.
- The project itself is MIT (`package.json` `license`, `LICENSE`).

## 10. Technical debt

### 10.1 npm audit

Re-run with `npm audit --json` on 2026-12-14T16:58:27Z (exit code 1).

| Severity | Count |
|---|---|
| Total | 26 |
| Critical | 2 |
| High | 11 |
| Moderate | 12 |
| Low | 1 |
| Info | 0 |

This is the same as the earlier recorded state of 26 total, 2 critical and 11 high.

Critical and high entries, with the chain from `npm ls`:

| Package | Severity | Reached through | Fix reported by npm |
|---|---|---|---|
| `cross-spawn` 7.0.6 | critical | `@modelcontextprotocol/sdk`, `eslint` | available |
| `proxy-addr` 2.0.7 | critical | `@modelcontextprotocol/sdk` -> `express` | available |
| `@modelcontextprotocol/sdk` 1.29.0 | high | direct (dev) | available |
| `body-parser` 2.3.0 | high | `@modelcontextprotocol/sdk` -> `express` | available |
| `zod` 4.4.3 | high | `@modelcontextprotocol/sdk` | available |
| `fast-uri` 3.1.4 | high | `@modelcontextprotocol/sdk` -> `ajv` | available |
| `ip-address` 10.2.0 | high | `@modelcontextprotocol/sdk` -> `express-rate-limit` | available |
| `js-yaml` 4.1.1 | high | `eslint` -> `@eslint/eslintrc` | available |
| `picomatch` 4.0.3 | high | `tsup` -> `tinyglobby` | available |
| `brace-expansion` 1.1.12 and 5.0.4 | high | `eslint` -> `minimatch`, `typescript-eslint` -> `minimatch` | available |
| `tar` 7.5.19 | high | `@huggingface/transformers` -> `onnxruntime-node` | available |
| `sharp` 0.34.5 | high | `@huggingface/transformers` | only by a semver-major upgrade of `@huggingface/transformers` to 4.3.2 |
| `@huggingface/transformers` 3.8.1 | high | direct (optional), through `sharp` | only by a semver-major upgrade to 4.3.2 |

Most of the MCP SDK advisories concern its HTTP transports and OAuth client; QueryPad speaks stdio only, but whether the bundled `dist/` output contains the affected code was not verified.
No fix was applied (`npm audit fix` is out of scope).

### 10.2 Blocked install scripts

npm 11.19.0 runs dependency install scripts only when allowed (`allow-scripts` is empty and `dangerously-allow-all-scripts` is false in this environment).
Observed in the `npm ci` output of this audit and again with `npm install-scripts ls`:

| Package | Script |
|---|---|
| `esbuild` 0.27.7 (through `tsup`) | `postinstall: node install.js` |
| `esbuild` 0.28.1 (through `tsx`) | `postinstall: node install.js` |
| `fsevents` 2.3.3 (through `tsx`, `rollup`) | install script present |
| `onnxruntime-node` 1.21.0 (through `@huggingface/transformers`) | `postinstall: node ./script/install` |
| `protobufjs` 7.6.5 (through `onnxruntime-web`) | `postinstall: node scripts/postinstall` |
| `sharp` 0.34.5 (through `@huggingface/transformers`) | `install: node install/check.js \|\| npm run build` |

Impact observed: the four baseline commands pass with all six blocked (section 4).
`onnxruntime-node` already ships a darwin arm64 binding in `bin/napi-v3/darwin/arm64`, but whether `inspect --embed` works with these scripts blocked was not tested (it also needs a model download); not verified.

### 10.3 Other debt found

1. **Credential leak on a failed attach** (section 7): DuckDB's error text contains the raw connection string and is printed unredacted.
2. **`verdicts.json` has a reader but no writer.**
   `readVerdicts` (`src/adapters/cli/artifacts.ts`) is used by `inspect`, `explain` and `prepareDataset`, but nothing creates the file, and the `accepted` value of `RelationshipVerdict` has no effect in `applyVerdicts`.
3. **`enrich` ignores curation and cache.**
   `src/adapters/cli/enrich.ts` re-profiles and re-infers without `applyVerdicts`, and `--apply` writes `semantic-model.yaml` and `.json` from those uncurated relationships.
4. **`glossary.json` is live without `--apply`.**
   It is written on every `enrich` and applied by `prepareDataset` on every `ask`, `mcp` and eval run.
5. **Re-inspect drops the applied glossary from the model files**, and `export-okf` reads those files (AGENTS.md finding 4).
6. **Stale embeddings cache.**
   `term-embeddings.json` is built from the model at `inspect --embed` time; when present, `ask` resolves terms over that cached catalog (lexical and vector) rather than the current curated model, while the MCP server never uses it.
   The two surfaces can resolve the same word differently.
7. **No cache freshness check.**
   `prepareDataset` reuses `relationships.json` and `schema.json` whenever they parse, even if the data changed after `inspect`.
8. **A test writes into a committed fixture folder.**
   `test/glossary.test.ts` "runEnrich builds the model, applies extracted terms, and writes glossary.json" runs `enrich --apply` on `fixtures/data`, leaving `fixtures/data/.datactx/` (observed after the baseline run).
   `test/ask.test.ts` and `test/mcp.test.ts` load `fixtures/data` through `prepareDataset`, which then applies that `glossary.json`.
   With `node --test` running files in separate processes, whether they see it depends on scheduling and on earlier runs; no failure was observed, but the isolation is not guaranteed.
9. **The read-only guard is a keyword allowlist.**
   Probed in this audit: `isReadOnlyQuery` accepts `SELECT * FROM read_text('/etc/hosts')` and `PRAGMA enable_profiling`, and rejects the harmless `SELECT 'a;DROP TABLE x'` because it splits on every `;`.
   For folder sources the in-memory database is writable, so the guard is the only protection; for `--db` sources DuckDB's `READ_ONLY` also applies.
   With `enable_external_access` on, an agent or MCP client can read any local file the process can read.
10. **Unbounded materialization.**
    Every query result is fully loaded before capping (section 6).
11. **Dead code, mostly left over from the retired web app.**
    `src/core/format/*.ts`, `src/core/charts/detect.ts`, `formatBytes` in `src/core/utils.ts`, `generateSql` in `src/ai/generate-sql.ts`, and the test helper `inspectFolder` in `src/adapters/cli/inspect.ts` (no test imports it).
    Browser-era leftovers remain in comments (`src/core/discovery/relationships.ts:17`, `src/core/agent/loop.ts:188`, `src/embed/transformers-embedder.ts:5`, `src/embed/embedder.ts:8`) and in the `anthropic-dangerous-direct-browser-access` request header (`src/ai/complete.ts:38` and `:253`).
12. **Version duplicated outside the version check.**
    `SERVER_VERSION = "0.7.0"` in `src/adapters/mcp/server.ts` is not compared by `scripts/check-version.mjs`, which checks only `package.json`, `package-lock.json` and `CHANGELOG.md`.
13. **Reports omit the model.**
    `SuiteConfig` (`src/evals/types.ts`) records neither model nor temperature.
14. **Unknown MCP tool is not an error result.**
    The toolkit's default branch returns text without `isError`, so an MCP client sees a normal result (`src/core/agent/toolkit.ts`).
15. **Agent mode is Anthropic-only** (`src/ai/complete.ts` `completeWithTools`).
16. **Core imports from `src/ai`.**
    `src/core/agent/ask-context.ts` imports `buildSchemaContext` at runtime from `src/ai/schema-context.ts`, and `loop.ts` and `toolkit.ts` import types from `src/ai/complete.ts`; the layering in `AGENTS.md:20-29` does not mention this direction.
17. **A comment names a file that does not exist.**
    `src/evals/run-engine.ts:29` gives a `glossary.json` inside the `evals/dataset-hard` folder as the example; the committed file is `evals/glossary-hard.json`.

## 11. datactx-app (read-only `gh` observation)

Commands, run on 2026-12-14T16:58:34Z:

```sh
gh repo view kiyeonjeon21/datactx-app
gh repo view kiyeonjeon21/datactx-app --json name,isPrivate,isArchived,pushedAt,createdAt,languages,defaultBranchRef,licenseInfo,description
```

`gh api`, `gh release list` and cloning were not used.

Observed:

| Field | Value |
|---|---|
| name | `datactx-app` |
| isPrivate | true |
| isArchived | false |
| createdAt | 2026-10-03T10:04:26Z |
| pushedAt | 2026-10-03T10:04:32Z |
| defaultBranchRef | `main` |
| languages | Swift (30466 bytes), Shell (2945 bytes) |
| licenseInfo | none |
| description | empty |

The README shown by `gh repo view` calls the repository "the embedding spike for QueryPad's native macOS desktop app (ROADMAP step 8 phase 2)" with a brand-independent name.
It describes one window with one terminal pane running a login shell and a libghostty interop probe.
It says the pane sits behind a `TerminalPane` protocol, that SwiftTerm is the active implementation, and that libghostty-vt is linked as an xcframework and probed at startup but not rendering, confined to `GhosttyProbe.swift`.
It gives `swift run` as the run command, names `ghostty-vt probe: simd=true roundTrip=true` on stdout as the success criterion, and says the xcframework is built from official ghostty source through `ghostling` with Zig pinned to 0.15.x and is not committed.
It does not mention a data channel, a Unix socket, MCP, `querypad`, or result panels.
No file other than the README was read.

Comparison with step 8 of `docs/history/typescript-roadmap.md` (lines 428-488):

| Claim (history line) | Verdict | Basis |
|---|---|---|
| A native macOS app in Swift embeds a libghostty terminal pane (428-430) | agree | Languages are Swift and Shell; the README calls it the native macOS app spike with a libghostty probe. AppKit use is not verified. |
| The app owns the querypad engine as a bundled subprocess and exposes the MCP tools over a socket it controls, driving native panels (431-435) | not verified | The README shown by `gh` mentions none of this. |
| Phase 1.1: the grounding A/B is built (438-441) | agree | It lives in this repository (`src/evals/arms.ts`, `runAbSuite`), not in datactx-app; its numbers are in section 5. |
| Phase 1.2: the qualitative session is still open (442-445) | not verified | Nothing observable through `gh`. |
| Phase 2: the embedding spike is done, as step 8 phase 2, in a repository named brand-independently (446) | agree | The README says exactly this. |
| Phase 2 date 2026-07-26 and local location `~/dev/personal/projects/datactx-app` (446) | not verified | GitHub shows the repository created and last pushed on 2026-10-03, which says nothing about local commit dates; the local path was not checked. |
| No official Swift package for the full GhosttyKit render path; the official route is libghostty-vt plus an own renderer, shown by `ghostling` (447-453) | not verified | The README builds the xcframework from `ghostling` and official ghostty source, which is consistent, but the upstream facts were not checked here. |
| `ghostling` builds with Zig 0.15.x (454-455) | agree | The README pins Zig 0.15.x for the same reason. |
| The spike app builds and runs with `ghostty-vt probe: simd=true roundTrip=true` (455-458) | not verified | The README states this line as a success criterion, not as an observed result, and nothing was built. |
| The pane is SwiftTerm behind a `TerminalPane` protocol; libghostty-vt is linked and probed, not rendering (459-461) | agree | The README says the same. |
| Phase 3: the data channel spawns `querypad mcp`, hosts it on an owner-only Unix socket and proxies every frame (464-467) | not verified | Not mentioned in the README shown; file contents were not read. |
| Phase 3: Claude Code joins through `querypad mcp-attach`, a bridge of about 35 lines, and stdio stays the engine's only transport (467-469) | agree for the QueryPad side | `src/adapters/cli/mcp-attach.ts` (36 lines) and its two tests exist here; the app side is not verified. |
| Phase 3: panels (live result table, activity feed, SQL headline), the real-agent session on the hard dataset, and the crash found by a human (470-483) | not verified | Nothing observable through `gh`; any model-dependent result there is previously reported only. |
| Phase 4: product skeleton (484-485) | not verified | Stated as a future phase in the history; `gh` shows nothing either way. |
| Constraints: macOS-only first, Node engine bundled in the `.app`, distribution gated on the rename (486-488) | not verified | Nothing observable through `gh`. |
| `ROADMAP.md:54`: the spike lives at `kiyeonjeon21/datactx-app` and is parked | agree on the location; "parked" not verified | The repository exists, private and not archived; parking is a local workspace state. |
