# Capability matrix

This matrix sets each capability of the TypeScript implementation (QueryPad) next to its planned Rust counterpart (Noetaxis).
The TypeScript column is taken from section 2 of the [Phase 0 audit](migration/audit.md), with each capability and classification copied verbatim.
The Rust workspace under `crates/` holds the Phase 1 foundation and the first Phase 2 pieces: core types, a native read-only SQLite connector, a contained DuckDB connector, a native read-only PostgreSQL connector that the CLI does not use yet, the execution router and the `noetaxis` CLI with `schema` and `query`.
Those rows, in the last table, are the only Rust cells that read Implemented and tested, and each names the tests that run it.
No TypeScript capability has a Rust counterpart yet, so the Rust column of every audit row in sections 2.1 to 2.5 reads Planned.
A Rust cell changes only when Rust code and a test that runs it exist, and it uses the same vocabulary as the audit.

## Legend

- **Implemented and tested**: the code exists and a named test (or engine eval case) runs it and asserts its result.
- **Partially tested**: the code exists, and a test covers part of it, but a named part (a file type, a backend, a transport, the real model call) has no test.
- **Experimental**: the code exists and a shipped command can reach it, but no automated test runs it; its behavior is known only from manual or token-spending runs.
- **Planned**: described in the documentation, absent from the code.
- **Unsupported**: present in the source but unreachable from every command and surface, or explicitly refused by the code.
- **Not applicable**: the capability belongs only to the planned Rust architecture and the audit has no row for it; it is not an audit status.

The first five definitions are the audit's own.
The audit's tables give the source files and the backing test behind each TypeScript status.

## 2.1 Discovery, model and curation

| Capability | TypeScript (QueryPad) | Rust (Noetaxis) | Notes |
|---|---|---|---|
| Folder loading (top-level scan, one in-memory table per supported file) | Partially tested | Planned | Only CSV is tested; the scan is not recursive. |
| DuckDB connection and `QueryRunner` | Implemented and tested | Planned | The only TypeScript file that imports the DuckDB binding. |
| Column profiling | Partially tested | Planned | No test asserts min, max, avg, null percent or top values. |
| Relationship scoring signals | Implemented and tested | Planned | Pure functions. |
| Relationship inference | Implemented and tested | Planned | Needs a `QueryRunner` for the value-overlap query. |
| Relationship identity (`relationshipKey`) | Implemented and tested | Planned | The key format is what `verdicts.json` is keyed by. |
| Semantic model derivation | Implemented and tested | Planned | Pure. |
| Semantic model YAML rendering | Implemented and tested | Planned | |
| Verdicts (`verdicts.json` curation) | Implemented and tested | Planned | No code writes `verdicts.json`. |
| Glossary parsing and merge | Implemented and tested | Planned | Pure. |
| Glossary re-application (`prepareDataset`) | Implemented and tested | Planned | The cached-artifact branch has no test of its own. |
| Glossary document loaders | Implemented and tested | Planned | |
| Term catalog | Implemented and tested | Planned | Pure. |
| Term search, lexical | Implemented and tested | Planned | Pure. |
| Term search, vector fusion (RRF) | Partially tested | Planned | Tested with hand-written vectors only. |
| Metric compiler | Implemented and tested | Planned | One-hop many-to-one joins only. |
| Explain (`buildExplanation`) | Implemented and tested | Planned | Pure. |
| OKF export (`buildOkfBundle`) | Implemented and tested | Planned | Pure. |
| SQL safety (`isReadOnlyQuery`, `stripSqlFences`) | Implemented and tested | Planned | A leading-keyword allowlist, not a sandbox. |
| SQL utilities (`quoteIdent`, `classifyType`) | Partially tested | Planned | `classifyType` matches DuckDB type names. |
| Shared types and helpers | Partially tested | Planned | |

## 2.2 Agent

| Capability | TypeScript (QueryPad) | Rust (Noetaxis) | Notes |
|---|---|---|---|
| Tool `list_tables` | Implemented and tested | Planned | |
| Tool `describe_table` | Implemented and tested | Planned | |
| Tool `sample_table` | Implemented and tested | Planned | |
| Tool `resolve_terms` | Implemented and tested | Planned | The MCP server is always lexical. |
| Tool `query_metric` | Implemented and tested | Planned | |
| Tool `run_sql` | Implemented and tested | Planned | |
| Tool subsetting (`only`) | Implemented and tested | Planned | Used by the `raw-sql` A/B arm. |
| Agent loop (tool use, self-correction, step budget) | Implemented and tested | Planned | Tested with a scripted model. |
| Planning pass | Implemented and tested | Planned | The effect on accuracy is model-dependent. |
| Verification pass | Implemented and tested | Planned | The effect on accuracy is model-dependent. |
| Grounding context (`buildAskContext`) | Implemented and tested | Planned | Pure. |

## 2.3 CLI commands

| Capability | TypeScript (QueryPad) | Rust (Noetaxis) | Notes |
|---|---|---|---|
| `help` and unknown-command handling | Implemented and tested | Planned | |
| `inspect` (folder) | Implemented and tested | Planned | |
| `inspect --embed` | Experimental | Planned | |
| `ask` | Partially tested | Planned | No test calls a real provider. |
| `enrich` | Partially tested | Planned | The LLM extraction has no test. |
| `explain` | Implemented and tested | Planned | |
| `export-okf` | Implemented and tested | Planned | |
| `mcp` | Partially tested | Planned | The stdio transport and shutdown have no test. |
| `mcp-attach` | Implemented and tested | Planned | |
| `eval engine` | Implemented and tested | Planned | Deterministic, no key. |
| `eval agent` | Partially tested | Planned | Scripted agent only. |
| `eval agent --ab` | Partially tested | Planned | Scripted agent only. |
| Eval dataset flags (`--dataset`, `--cases-file`, `--glossary`) | Implemented and tested | Planned | |
| Terminal result rendering | Implemented and tested | Planned | |

## 2.4 Sources and attach

| Capability | TypeScript (QueryPad) | Rust (Noetaxis) | Notes |
|---|---|---|---|
| Source resolution (folder or `--db`) | Implemented and tested | Planned | |
| Connection-string parsing and redaction | Implemented and tested | Planned | A failed attach prints the engine message unredacted. |
| Attach SQLite | Implemented and tested | Planned | |
| Attach Postgres | Partially tested | Planned | Only connection-string parsing is tested. |
| Attach MySQL | Partially tested | Planned | Only connection-string parsing is tested. |
| `--schema` filter and `maxTables` cap | Experimental | Planned | `maxTables` is not reachable from the CLI. |

## 2.5 MCP, AI, embeddings, formatters, charts, evals

| Capability | TypeScript (QueryPad) | Rust (Noetaxis) | Notes |
|---|---|---|---|
| MCP server (`createMcpServer`, `prepareTools`) | Implemented and tested | Planned | |
| MCP-only tool `describe_dataset` | Implemented and tested | Planned | Defined in the server, not in the toolkit. |
| Anthropic completion (streaming and tool use) | Experimental | Planned | |
| OpenAI completion (single-shot) | Experimental | Planned | |
| OpenAI agent (tool-use) mode | Unsupported | Planned | `ask` falls back to single-shot. |
| Credential resolution from the environment | Experimental | Planned | |
| Single-shot SQL prompt | Experimental | Planned | |
| Embeddings (Transformers.js, `Xenova/all-MiniLM-L6-v2`, 384 dims) | Experimental | Planned | Optional dependency loaded by dynamic import. |
| Result formatters (`exportCsv`, `exportJson`, `exportMarkdown`) | Unsupported | Planned | No caller in `src/`. |
| Chart detection (`detectChartConfig`) | Unsupported | Planned | No caller in `src/`. |
| Eval grading | Implemented and tested | Planned | |
| Engine suite | Implemented and tested | Planned | |
| Agent suite | Partially tested | Planned | Real-model runs not reproduced. |
| A/B arms | Implemented and tested | Planned | |
| Eval reports | Partially tested | Planned | |

## Rust architecture

The first six rows split the audit's Planned row "Rust core, `noetaxis` CLI, `noetaxisd` host" into its parts, so their TypeScript cell keeps the audit's Planned.
The next three rows are the audit's other Planned rows.
The remaining rows have no audit entry, because they exist only in the Rust plan.
Test files are under `crates/`; a test named with `::` is a unit test in that source file.

| Capability | TypeScript (QueryPad) | Rust (Noetaxis) | Notes |
|---|---|---|---|
| Core types (identifiers, metadata, structured errors, configuration with credential redaction, connector traits) | Planned | Implemented and tested | ROADMAP Phase 1. Unit tests in `noetaxis-core/src/ident.rs`, `metadata.rs`, `error.rs`, `config.rs` and `connector.rs`. |
| Capability reporting | Planned | Implemented and tested | Unit tests in `noetaxis-core/src/capability.rs`; `noetaxis-core/tests/sqlite.rs` "sqlite_capabilities_report_what_the_connector_does" checks the SQLite report on the connector and the connection. |
| Bounded result streaming (Arrow `RecordBatch` stream, `max_batch_rows`) | Planned | Implemented and tested | Unit tests in `noetaxis-core/src/stream.rs`; `noetaxis-core/tests/sqlite_query.rs` "a_large_result_arrives_in_bounded_batches" and "an_endless_result_is_stepped_on_demand". |
| `noetaxis` CLI: `schema` | Planned | Implemented and tested | `noetaxis-cli/tests/schema.rs` for SQLite; `noetaxis-cli/tests/sources_schema.rs` for CSV, Parquet, JSON and a DuckDB database file. |
| `noetaxis` CLI: `query` | Planned | Implemented and tested | `noetaxis-cli/tests/query.rs` for SQLite; `noetaxis-cli/tests/sources_query.rs` for each file kind, several CSV files joined under their file stems, a DuckDB database file and write refusal; one tab-separated output format. |
| `noetaxisd` host | Planned | Planned | ROADMAP Phase 4. |
| Interactive `verify` command for verdicts | Planned | Planned | Nothing writes `verdicts.json` today. |
| Hosted (BYOK API) embeddings as an upgrade to the local model | Planned | Planned | |
| Native macOS app | Planned | Planned | ROADMAP Phase 6. |
| Execution router | Not applicable | Implemented and tested | ROADMAP Phase 2. `noetaxis-core/src/route.rs` picks native SQLite, embedded DuckDB or native PostgreSQL from source kinds and refuses mixes, a PostgreSQL URL with a local file as out of scope until Phase 8; unit tests `route::tests::*` and `noetaxis-cli/tests/routing.rs` (`query --route`, content detection under misleading names, refusals). No capability, resource or cost input yet, and a decision naming native PostgreSQL is not run by the CLI yet, although the core's `postgres` connector exists ([ADR 0008](decisions/0008-execution-routing.md), [ADR 0009](decisions/0009-postgresql-connector.md)). |
| Session protocol | Not applicable | Planned | ROADMAP Phase 4. |
| Native read-only SQLite connector (`rusqlite` with `bundled`, `column_decltype` and `hooks`, behind the `sqlite` feature) | Not applicable | Implemented and tested | ROADMAP Phase 1. `noetaxis-core/tests/sqlite.rs` and `noetaxis-core/tests/sqlite_query.rs`, including "discovery_leaves_fixture_bytes_unchanged" and "missing_path_is_a_connection_error_and_is_not_created". |
| SQLite schema discovery | Not applicable | Implemented and tested | `noetaxis-core/tests/sqlite.rs` "discovers_the_full_fixture_schema", "identifiers_keep_their_exact_case" and "foreign_keys_resolve_to_declared_names". |
| Read-only query execution with write refusal | Not applicable | Implemented and tested | `noetaxis-core/tests/sqlite_query.rs` "write_statements_are_refused_as_read_only" and "statements_that_change_files_or_the_connection_are_refused" (`Error::ReadOnly`), plus the type-conversion tests in the same file. |
| Query cancellation | Not applicable | Implemented and tested | `noetaxis-core/tests/sqlite_query.rs` "cancel_between_batches_ends_the_stream_as_cancelled", "cancel_interrupts_a_query_blocked_in_execute" and "cancel_before_any_query_does_not_affect_the_next_query" (`Error::Cancelled`). The CLI does not wire Ctrl-C to it. |
| Native PostgreSQL connector | Not applicable | Implemented and tested | ROADMAP Phase 2. Read-only, on `tokio-postgres` behind the `postgres` feature of `noetaxis-core`, tested against a real `postgres:18.7` server (`scripts/postgres-fixture.sh`, a service container in CI): connection from a URL with the password redacted, `sslmode` `disable`, `require` and `verify-full`, two read-only layers, discovery, and plain-type queries (`boolean`, integers, text) in bounded batches. `noetaxis-core/tests/postgres_readonly.rs` "every_forbidden_action_is_refused_before_execution", "the_read_only_transaction_refuses_a_write_the_client_check_accepts" and "a_session_setting_changed_by_a_function_does_not_outlive_the_query"; `tests/postgres_tls.rs`; `tests/postgres_redaction.rs`; `tests/postgres_discovery.rs` "discovery_matches_the_fixture_exactly"; `tests/postgres_query.rs` "text_and_integer_columns_with_nulls_have_exact_schema_and_values", "max_batch_rows_bounds_every_batch" and "capabilities_match_behavior_and_the_server_version_is_reported"; unit tests `postgres::readonly::tests::*` and `postgres::url::tests::*` ([ADR 0009](decisions/0009-postgresql-connector.md)). Not built yet: the full type mapping (other types are `Error::Conversion`), query cancellation (`Error::Unsupported`) and resource limits, and the CLI integration. |
| Native DuckDB connector | Not applicable | Implemented and tested | ROADMAP Phase 2. Contained, read-only, behind the `duckdb` feature: one or more CSV, Parquet or JSON files together, or one DuckDB database file; discovery, bounded streaming and cancellation. `noetaxis-core/tests/duckdb.rs` "several_files_are_queried_together", "colliding_file_names_are_config_errors", "database_file_answers_tables_and_views", "discover_lists_database_tables_and_views", "cancel_interrupts_a_long_query" and "capabilities_match_behavior", and `noetaxis-core/tests/duckdb_containment.rs` ([ADR 0007](decisions/0007-embedded-duckdb.md)). No resource limits yet. |
| iOS and iPadOS clients | Not applicable | Planned | ROADMAP Phase 7. |
