# Capability matrix

This matrix sets each capability of the TypeScript implementation (QueryPad) next to its planned Rust counterpart (Noetaxis).
The TypeScript column is taken from section 2 of the [Phase 0 audit](migration/audit.md), with each capability and classification copied verbatim.
The Rust workspace under `crates/` holds Phases 1 and 2: core types, a native read-only SQLite connector, a contained DuckDB connector for CSV, Parquet and JSON files and DuckDB database files, a native read-only PostgreSQL connector, the execution router, per-query limits and the `noetaxis` CLI with `schema` and `query` over all of these sources.
Phase 3 has started: the core holds an engine-agnostic intelligence engine for column profiling and relationship discovery, which the CLI runs with `profile` and `discover`.
The rows of Phases 1 and 2, in the last table, and four rows of section 2.1, column profiling and relationship scoring signals, inference and identity, are the only Rust cells that do not read Planned, and each names the tests that run it.
No other capability in sections 2.1 to 2.5 has a Rust counterpart yet, so the Rust column of every other audit row there reads Planned.
The parity row of the last table compares the Rust CLI with the TypeScript oracle on three CSV fixtures for the tables, columns, types and rows both read, and on every CSV file of `fixtures/data`, `evals/dataset` and `evals/dataset-hard` for column profiles and inferred relationships; it backs the four Rust cells of section 2.1 and migrates no other capability in sections 2.1 to 2.5.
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
| Column profiling | Partially tested | Partially tested | No test asserts min, max, avg, null percent or top values. Rust: `noetaxis_core::intelligence`, kind from the Arrow type ([ADR 0010](decisions/0010-intelligence-engine-boundary.md)); unit tests `intelligence::profile::tests::*` and `intelligence::kind::tests::*` on a stub connection, `noetaxis-cli/tests/profile.rs` "profile_prints_every_field_of_every_column_of_the_fixtures", "profile_reads_every_file_of_the_hard_dataset" and "statement_timeout_stops_profile_and_discover_with_status_4", and the parity check's profile tests on three datasets. Only CSV files on embedded DuckDB are tested; Parquet, JSON, SQLite and PostgreSQL have no test. |
| Relationship scoring signals | Implemented and tested | Implemented and tested | Pure functions. Rust: unit tests `intelligence::signals::tests::*`, ported from `test/discovery.test.ts`, run with no engine, and the parity check compares the four signals of every relationship. |
| Relationship inference | Implemented and tested | Partially tested | Needs a `QueryRunner` for the value-overlap query. Rust: needs a `Connection`; unit tests `intelligence::relationships::tests::*` on a stub connection, `noetaxis-cli/tests/discover.rs` "discover_finds_exactly_the_two_fixture_relationships" and "discover_meets_every_relationship_case_of_the_hard_evaluation", which reads the relationship cases of `evals/cases/engine-hard.json`, and the parity check's discover tests on three datasets. Only CSV files on embedded DuckDB are tested; Parquet, JSON, SQLite and PostgreSQL have no test. |
| Relationship identity (`relationshipKey`) | Implemented and tested | Implemented and tested | The key format is what `verdicts.json` is keyed by. Rust: `intelligence::relationships::tests::relationship_key_is_directional_and_stable`, and the parity check compares the key of every relationship with the oracle's `relationshipKey`. |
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
Test files are under `crates/`, except the parity check under `test/parity/`; a test named with `::` is a unit test in that source file.

| Capability | TypeScript (QueryPad) | Rust (Noetaxis) | Notes |
|---|---|---|---|
| Core types (identifiers, metadata, structured errors, configuration with credential redaction, connector traits) | Planned | Implemented and tested | ROADMAP Phase 1. Unit tests in `noetaxis-core/src/ident.rs`, `metadata.rs`, `error.rs`, `config.rs` and `connector.rs`. |
| Capability reporting | Planned | Implemented and tested | Unit tests in `noetaxis-core/src/capability.rs`; `noetaxis-core/tests/sqlite.rs` "sqlite_capabilities_report_what_the_connector_does" checks the SQLite report on the connector and the connection. |
| Bounded result streaming (Arrow `RecordBatch` stream, `max_batch_rows`) | Planned | Implemented and tested | Unit tests in `noetaxis-core/src/stream.rs`; `noetaxis-core/tests/sqlite_query.rs` "a_large_result_arrives_in_bounded_batches" and "an_endless_result_is_stepped_on_demand". |
| `noetaxis` CLI: `schema` | Planned | Implemented and tested | `noetaxis-cli/tests/schema.rs` for SQLite; `noetaxis-cli/tests/sources_schema.rs` for CSV, Parquet, JSON and a DuckDB database file; `noetaxis-cli/tests/postgres.rs` "schema_prints_the_fixture_for_both_schemes" for a `postgres://` and a `postgresql://` URL against the fixture server. |
| `noetaxis` CLI: `query` | Planned | Implemented and tested | `noetaxis-cli/tests/query.rs` for SQLite; `noetaxis-cli/tests/sources_query.rs` for each file kind, several CSV files joined under their file stems, a DuckDB database file and write refusal; `noetaxis-cli/tests/postgres.rs` for a PostgreSQL URL: "query_prints_the_fixture_products_exactly", "query_prints_every_mapped_type_losslessly", "writes_are_refused_and_leave_the_table_unchanged", and "successful_commands_never_print_the_password", "failing_commands_never_print_the_password" and "a_url_without_a_password_needs_pgpassword" for a password from the URL or `PGPASSWORD`; one tab-separated output format, whose cells for every Arrow type are documented in `noetaxis-cli/src/query.rs`. The five limit flags and exit statuses 3 and 4: `noetaxis-cli/tests/limits.rs`, among them "a_result_within_the_row_limit_prints_every_row_and_exits_0", "invalid_limit_values_are_usage_errors_before_any_source_is_opened", "duckdb_limit_flags_are_refused_for_a_query_that_runs_on_sqlite" and "route_accepts_and_ignores_every_limit_flag". |
| `noetaxisd` host | Planned | Planned | ROADMAP Phase 4. |
| Interactive `verify` command for verdicts | Planned | Planned | Nothing writes `verdicts.json` today. |
| Hosted (BYOK API) embeddings as an upgrade to the local model | Planned | Planned | |
| Native macOS app | Planned | Planned | ROADMAP Phase 6. |
| Execution router | Not applicable | Implemented and tested | ROADMAP Phase 2. `noetaxis-core/src/route.rs` picks native SQLite, embedded DuckDB or native PostgreSQL from source kinds and refuses mixes, a PostgreSQL URL with a local file as out of scope until Phase 8; unit tests `route::tests::*` and `noetaxis-cli/tests/routing.rs` (`query --route`, content detection under misleading names, refusals, and "route_on_a_postgres_url_names_native_postgres_without_connecting"). The CLI runs every decision, native PostgreSQL included, through the core's `postgres` connector. No capability, resource or cost input yet ([ADR 0008](decisions/0008-execution-routing.md), [ADR 0009](decisions/0009-postgresql-connector.md)). |
| Session protocol | Not applicable | Planned | ROADMAP Phase 4. |
| Native read-only SQLite connector (`rusqlite` with `bundled`, `column_decltype` and `hooks`, behind the `sqlite` feature) | Not applicable | Implemented and tested | ROADMAP Phase 1. `noetaxis-core/tests/sqlite.rs` and `noetaxis-core/tests/sqlite_query.rs`, including "discovery_leaves_fixture_bytes_unchanged" and "missing_path_is_a_connection_error_and_is_not_created". Per-query row limits, applied without converting any row past the limit, and statement timeouts, the timeout through SQLite's interrupt: `noetaxis-core/tests/sqlite_limits.rs` "a_cut_off_result_yields_exactly_max_rows_then_the_row_limit", "a_row_past_the_limit_is_never_converted", "a_result_within_the_row_limit_ends_cleanly", "a_statement_past_its_timeout_fails_with_the_timeout", "the_timeout_counts_the_time_between_batches", "a_timeout_does_not_leak_into_later_queries" and "a_cancel_under_a_long_timeout_is_still_a_cancellation"; through the CLI, `noetaxis-cli/tests/limits.rs` "max_rows_cuts_the_sqlite_fixture_off_with_a_notice_and_status_3", "max_rows_never_converts_a_sqlite_row_past_the_limit" and "statement_timeout_stops_the_recursive_cte_on_the_sqlite_fixture_with_status_4". |
| SQLite schema discovery | Not applicable | Implemented and tested | `noetaxis-core/tests/sqlite.rs` "discovers_the_full_fixture_schema", "identifiers_keep_their_exact_case" and "foreign_keys_resolve_to_declared_names". |
| Read-only query execution with write refusal | Not applicable | Implemented and tested | `noetaxis-core/tests/sqlite_query.rs` "write_statements_are_refused_as_read_only" and "statements_that_change_files_or_the_connection_are_refused" (`Error::ReadOnly`), plus the type-conversion tests in the same file. |
| Query cancellation | Not applicable | Implemented and tested | SQLite: `noetaxis-core/tests/sqlite_query.rs` "cancel_between_batches_ends_the_stream_as_cancelled", "cancel_interrupts_a_query_blocked_in_execute" and "cancel_before_any_query_does_not_affect_the_next_query" (`Error::Cancelled`). DuckDB: `noetaxis-core/tests/duckdb.rs` "cancel_interrupts_a_long_query". PostgreSQL, through the server's cancel token: `noetaxis-core/tests/postgres_cancel.rs` "a_running_query_is_cancelled_on_the_server_and_the_connection_stays_usable", "a_cancel_while_the_stream_waits_for_rows_ends_the_stream_with_cancelled", "idle_cancels_do_not_reach_the_next_query", "cancels_racing_short_queries_never_leave_the_session_unusable" and "cancels_racing_discovery_never_leave_the_session_unusable". The CLI does not wire Ctrl-C to it. |
| Native PostgreSQL connector | Not applicable | Implemented and tested | ROADMAP Phase 2. Read-only, on `tokio-postgres` behind the `postgres` feature of `noetaxis-core`, tested against a real `postgres:18.7` server (`scripts/postgres-fixture.sh`, a service container in CI): connection from a URL with the password redacted, `sslmode` `disable`, `require` and `verify-full`, two read-only layers, discovery, every listed type mapped to Arrow exactly or refused with a cast to text, the session time zone fixed to UTC, server-side cancellation, and bounded batches; the `noetaxis` CLI opens it for `postgres://` and `postgresql://` URLs. `noetaxis-core/tests/postgres_readonly.rs` "every_forbidden_action_is_refused_before_execution", "the_read_only_transaction_refuses_a_write_the_client_check_accepts" and "a_session_setting_changed_by_a_function_does_not_outlive_the_query"; `tests/postgres_tls.rs`; `tests/postgres_redaction.rs`; `tests/postgres_discovery.rs` "discovery_matches_the_fixture_exactly"; `tests/postgres_query.rs` "text_and_integer_columns_with_nulls_have_exact_schema_and_values", "max_batch_rows_bounds_every_batch" and "capabilities_match_behavior_and_the_server_version_is_reported"; `tests/postgres_types.rs` "every_mapped_type_has_its_arrow_type_metadata_and_exact_values", "every_value_matches_the_text_the_server_prints", "numerics_are_exact_decimals_exact_text_or_refused_with_a_cast", "inexact_temporal_values_and_other_arrays_are_refused_with_a_cast_that_reads_them", "the_session_time_zone_is_utc_whatever_the_role_default", "unsupported_types_are_refused_naming_the_column_and_the_type" and "non_plain_types_stream_in_bounded_batches_with_exact_values"; `tests/postgres_cancel.rs`; unit tests `postgres::readonly::tests::*`, `postgres::url::tests::*`, `postgres::decode::tests::*` and `postgres::stream::tests::*` ([ADR 0009](decisions/0009-postgresql-connector.md)). Per-query row limits and statement timeouts: `QueryOptions::max_rows` cuts the result off with a final `Error::RowLimit`, without fetching or converting any row past the limit beyond a one-row check, and `QueryOptions::statement_timeout` is the server's `statement_timeout`, set with `SET LOCAL` inside the read-only transaction, failing with `Error::Timeout` distinct from `Error::Cancelled`; `noetaxis-core/tests/postgres_limits.rs` "a_cut_off_result_yields_exactly_max_rows_then_the_row_limit", "a_row_past_the_limit_is_never_converted", "a_result_within_the_row_limit_ends_cleanly", "a_statement_past_its_timeout_fails_with_the_timeout", "a_timeout_does_not_leak_into_later_queries", "the_timeout_bounds_each_fetch_of_the_portal_not_the_whole_result" and "a_cancel_under_a_long_timeout_is_still_a_cancellation", the unit test `postgres::worker::tests::no_fetch_asks_for_rows_past_the_row_limit`, and through the CLI `noetaxis-cli/tests/postgres.rs` "max_rows_cuts_the_products_off_with_a_notice_and_status_3" and "statement_timeout_stops_a_long_query_with_status_4". Types outside the mapping, such as `timetz`, `money` or ranges, are `Error::Conversion`. |
| Native DuckDB connector | Not applicable | Implemented and tested | ROADMAP Phase 2. Contained, read-only, behind the `duckdb` feature: one or more CSV, Parquet or JSON files together, or one DuckDB database file; discovery, bounded streaming and cancellation. `noetaxis-core/tests/duckdb.rs` "several_files_are_queried_together", "colliding_file_names_are_config_errors", "database_file_answers_tables_and_views", "discover_lists_database_tables_and_views", "cancel_interrupts_a_long_query" and "capabilities_match_behavior", and `noetaxis-core/tests/duckdb_containment.rs` ([ADR 0007](decisions/0007-embedded-duckdb.md)). Per-query row limits and statement timeouts, and the session's memory limit and thread count set explicitly (4 GiB and 4 threads by default, configurable through `DuckDbLimits`) before the configuration is locked: `noetaxis-core/tests/duckdb_limits.rs` "a_cut_off_result_yields_exactly_max_rows_then_the_row_limit", "the_row_limit_cuts_inside_an_engine_chunk", "a_result_within_the_row_limit_ends_cleanly", "a_statement_past_its_timeout_fails_with_the_timeout", "the_timeout_counts_the_time_between_chunks", "a_timeout_does_not_leak_into_later_queries", "a_cancel_under_a_long_timeout_is_still_a_cancellation", "a_session_reports_the_configured_memory_limit_and_threads", "a_session_without_limits_reports_the_defaults" and "sql_cannot_change_the_memory_limit_or_threads"; through the CLI, `noetaxis-cli/tests/limits.rs` "max_rows_cuts_a_csv_file_off_with_a_notice_and_status_3", "max_rows_cuts_a_duckdb_database_off_with_a_notice_and_status_3", "statement_timeout_stops_a_long_duckdb_query_over_a_csv_file_with_status_4", "statement_timeout_stops_a_long_query_on_a_duckdb_database_with_status_4" and "duckdb_limit_flags_are_the_settings_the_session_reports". |
| Parity with the TypeScript oracle on the CSV fixtures and the two evaluation datasets (discovery, query results, column profiles and inferred relationships) | Not applicable | Implemented and tested | ROADMAP Phases 2 and 3. `test/parity/rust-parity.test.ts` runs the built `target/debug/noetaxis` and the oracle's own `loadFolder` and `db.query` from `src/` live on `fixtures/data/users.csv`, `payments.csv` and `events.csv`, and compares table names, column names, column order and types, six queries, two of them joins across two files, and `select version()`. On every CSV file of `fixtures/data`, `evals/dataset` and `evals/dataset-hard`, each dataset in its own oracle database, it compares `noetaxis profile` with the oracle's `profileTable` (tables, row counts, column counts and, per column, name, type, kind, null count, null percent, distinct count, min, max, avg and top values) and `noetaxis discover` with its `discoverRelationships` and `relationshipKey` (the set of keys and, per key, endpoints, confidence, cardinality and the four signals). Its intended differences, each with its reason in the file and in its output, are the only normalizations: `schema-qualifier` (Rust names a table `"main"."users"`, the oracle `users`), `schema-identifier-quoting` (Rust double-quotes identifiers), `schema-column-position` (Rust prints a 1-based column position, checked against the oracle's column order), `schema-nullability` (Rust prints NULL or NOT NULL, which the oracle does not report), `query-text-quoting` (Rust prints text single-quoted), `query-real-rendering` (Rust prints an integral DOUBLE as `42.0`), `query-unordered-row-order` (rows of a query without ORDER BY are compared as a multiset), `engine-version` (the oracle runs DuckDB v1.5.3 and Rust the bundled v2.0.1), `profile-generated-at` (the oracle stamps each table profile with its caller's clock, which Rust does not print, so that the output is the same on every run) and `relationship-order` (Rust orders relationships by confidence and then by key, the oracle by confidence and then by insertion order). No column kind differs on the three datasets, so no entry covers `classifyType`. Any other difference fails a test, and so does an intended difference that no comparison exercises. Run with `cargo build -p noetaxis-cli && node --import tsx --test test/parity/rust-parity.test.ts` after `npm ci`; offline. |
| iOS and iPadOS clients | Not applicable | Planned | ROADMAP Phase 7. |
