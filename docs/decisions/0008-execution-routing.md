# ADR 0008: Execution routing

Status: Accepted (2026-12-15)

## Context

`ROADMAP.md` places execution routing in Phase 2, and its principles say to run a single-source query in the source database and to use DuckDB for local data and cross-source work, but not as a gateway.
[ADR 0007](0007-embedded-duckdb.md) added a contained DuckDB connector, and the core already had a read-only SQLite connector; the `noetaxis` CLI still sent every path to SQLite.
With two engines, something has to decide which one runs a query over the sources a person names, and has to refuse a target that no single engine can run, before anything is opened.
Cross-source execution, where one query reads a PostgreSQL server and a local file, belongs to Phase 8 ("Verification and federation") and must be refused until then, not attempted.
[overview.md](../architecture/overview.md) places the router above the connectors and forbids libnoetaxis from depending on it, and the crate layout of [ADR 0002](0002-initial-crate-boundaries.md) keeps one core crate whose layer rules hold at module level.
This ADR records how the router decides, what it returns, how the CLI tells what a source is, and where the line between the router and the engines runs.

## Alternatives

### Branch on the source in the CLI

The CLI could match on what it detected and call a connector directly.
That is the least code, but the rules would live in a surface: the daemon of Phase 4 and the MCP server of Phase 5 would each need their own copy, and the rules could only be tested by spawning the binary.
Rejected.

### Route through DuckDB for every source

DuckDB could attach SQLite and PostgreSQL and run every query, which makes a single engine the router.
That makes DuckDB the gateway the ROADMAP principles rule out, and a single-source SQLite query would no longer run in SQLite.
Rejected.

### Route from the capabilities each connector reports

[overview.md](../architecture/overview.md) says the router will choose from the capabilities each connector reports.
Today each source kind has exactly one connector that can read it, so a capability check would only restate the kind, and it would need a connector to exist before deciding, which is the opposite of refusing before anything is opened.
Deferred: capabilities matter once two engines can read the same kind, for example a SQLite file read by DuckDB for cross-source work.

### A pure function over source names and kinds in the core

This is the chosen option.

## Choice

The router is the module `noetaxis_core::route` (`crates/noetaxis-core/src/route.rs`), whose module documentation is the specification.
`route(&[SourceConfig]) -> Result<RouteDecision>` reads only the name and the `SourceKind` of each source; it never reads a location, touches the file system or opens a connection.

### Source kinds

`SourceKind` has four values: `Sqlite` (`sqlite`), `File` (`file`, a CSV, Parquet or JSON file), `DuckDb` (`duckdb`, a DuckDB database file) and `Postgres` (`postgres`).
`DuckDb` and `Postgres` are new; as ADR 0007 decided for `File`, a kind says what the source is, and the router says which engine reads it.
`config::tests::kind_names_agree_in_every_form` checks that `as_str`, `Display` and the serialized form agree.

### Rules

The rules are checked from top to bottom, and the first one that matches wins.
SQLite, DuckDB database files and PostgreSQL are database sources; CSV, Parquet and JSON files are local files.

| Target | Outcome | Router test |
| --- | --- | --- |
| No source | Refused: there is nothing to query | `route_refuses_an_empty_target` |
| A PostgreSQL source with any SQLite, DuckDB database or local file source | Refused: cross-source execution is out of scope until Phase 8 | `route_refuses_postgres_with_a_file_as_cross_source` |
| More than one database source | Refused: one query reads one database | `route_refuses_two_databases` |
| A SQLite database with local files | Refused: a SQLite database is not queried together with local files | `route_refuses_sqlite_with_a_file` |
| A DuckDB database file with local files | Refused: a DuckDB database file is not queried together with local files | `route_refuses_database_file_with_a_file` |
| One SQLite database | `Engine::Sqlite`, printed `native SQLite` | `route_single_sqlite_source_runs_natively` |
| One or more local files | `Engine::DuckDb`, printed `embedded DuckDB` | `route_one_file_runs_on_embedded_duckdb`, `route_several_files_run_together_on_embedded_duckdb` |
| One DuckDB database file | `Engine::DuckDb`, printed `embedded DuckDB` | `route_duckdb_database_file_runs_on_embedded_duckdb` |
| One PostgreSQL source | `Engine::Postgres`, printed `native PostgreSQL` | `route_lone_postgres_source_runs_natively` |

The router tests are unit tests in `route::tests`.
A single-source target runs in its own engine, as the ROADMAP principle asks, and DuckDB is chosen only for what it reads itself: local files and its own database files.

### The decision value

`RouteDecision` holds the `Engine`, the source names in the order given, and the reason as one sentence, read through `engine()`, `sources()` and `reason()`.
`Engine` names an engine; it is not a handle to one and carries no engine type.
Its `Display` form is three labelled lines without a trailing newline:

```text
engine: embedded DuckDB
sources: fixtures/data/users.csv, fixtures/data/payments.csv
reason: local data files are read together by embedded DuckDB in one read-only session
```

The second line is `source:` for one source and `sources:` with comma-separated names for several (`route_decision_prints_three_lines`).
A decision only says which engine is responsible; whether a connector for it is available is the caller's concern.

### Refusals

A refused target is `Error::Routing { message }`, displayed as `cannot route the query: <message>`.
The cross-source refusal reads `cross-source execution is out of scope until Phase 8: PostgreSQL source <names> cannot be queried together with local source <names>`.
Each other refusal has its own message, as in the rules table, and does not mention Phase 8; the ones about a mix name the kinds and the sources involved.
Messages name sources only by their source name, never by location or credential, and hold no line break (`route_refusal_names_sources_but_not_locations`).
Through the CLI a refusal is a one-line `error:` on stderr, exit code 1 and an empty stdout, with or without `--route`.

### How sources are detected

Detection lives in the CLI, in `crates/noetaxis-cli/src/source.rs`, because it reads the file system and the router must not.
It turns each command-line argument into a `SourceConfig`, applying these rules from top to bottom:

1. An argument starting with `postgres://` or `postgresql://`, compared ASCII case-insensitively, is a `Postgres` source.
   Nothing is opened or resolved.
   Its name and location keep only the scheme, the host and the path: the text after the last `@` of the URL, up to the first `?` or `#` after that `@`.
   The userinfo, the whole query string and the fragment are dropped, so a password given as userinfo or as a `password` query parameter, in any letter case or percent-encoding, is neither stored nor printed.
   When a `?` or `#` comes before the last `@`, that `@` may belong to the query string or fragment, and the text after it may hold a password, so only the scheme is kept.
2. Any other argument is a local path, and up to its first 16 bytes decide by content, whatever the extension: the SQLite header `SQLite format 3` followed by a zero byte at offset 0 is `Sqlite`, and DuckDB's magic bytes `DUCK` at offset 8 are `DuckDb`.
3. Otherwise the extension `csv`, `parquet` or `json`, compared ASCII case-insensitively, makes a `File`.
4. Otherwise a zero-byte file is `Sqlite`, which is where every path went before this decision.
5. Anything else, and a path that is missing, is not a regular file or cannot be read, is `Error::Connection` naming the path as given.

A database is recognized by content because a copy may carry any name; a CSV or JSON file is text and has no header to recognize, so its extension decides.
The magic bytes are not taken from upstream documentation: `source::tests::duckdb_magic_matches_the_committed_fixture` checks both headers against `sample.db` and against `warehouse.duckdb`, which the bundled DuckDB v2.0.1 wrote.
The name and the location of a local source are the path exactly as given.

The CLI detects every source, then routes, then builds a connector; a source that cannot be detected and a refused target both fail before any connector is built.
Detection reads the first bytes of each local file and never creates or changes one; the PostgreSQL URL is never opened, so the cross-source refusal makes no connection attempt.

### The engine-agnostic boundary

- The `route` module is compiled in every build of `noetaxis-core`, with no feature, and its tests run under `cargo test -p noetaxis-core --no-default-features`.
- Its public items, `Engine`, `RouteDecision` and `route`, mention no `duckdb` or `rusqlite` type and no item of the feature-gated `sqlite` and `duckdb` modules.
  Engine crate paths appear only in `src/sqlite*` and `src/duckdb*`.
- No other core module uses `route`, and `route` uses no connector, so the layer rule of [overview.md](../architecture/overview.md) holds at module level, as it does for the connectors.
- The caller maps an `Engine` to a connector type.
  In the CLI, `run` in `crates/noetaxis-cli/src/main.rs` sends `Engine::Sqlite` to `SqliteConnector`, `Engine::DuckDb` to `DuckDbConnector` and `Engine::Postgres` to `PostgresConnector`, through code that is generic over the `Connector` and `Connection` traits once the connector is built.
- `Connector::from_configs(Vec<SourceConfig>)` is the only way a session over several sources is opened.
  Its provided default accepts exactly one configuration and delegates to `from_config` (`connector::tests::from_configs_default_opens_exactly_one_source`), which is what SQLite uses.
  The DuckDB connector overrides it to take one or more local files, or exactly one DuckDB database file, as its module documentation states.
  The CLI calls no engine-specific constructor for SQLite or DuckDB; for the one PostgreSQL source it calls `PostgresConnector::from_url` with the URL as given, because detection drops the parts of the URL that connecting needs ([ADR 0009](0009-postgresql-connector.md)).
- The DuckDB connector checks its configurations again on its own: a database file with any other source, or a kind it cannot read, is `Error::Config` (`invalid_targets_are_config_errors`), so a caller that skips the router still cannot open a mixed session.

### `--route`

`noetaxis query --route <PATH>... <SQL>` prints the decision on stdout and exits 0 without building a connector, so the SQL is neither parsed nor run and no source is opened by an engine.
`noetaxis query --help` lists the flag.
A refused target is an error with `--route` too.
Every limit flag of `noetaxis query` is accepted and ignored with `--route`, so the printed decision is the same with or without them (`route_accepts_and_ignores_every_limit_flag`).
`schema` takes one source and routes it the same way, without a flag.

### The CLI after this decision

`noetaxis schema <PATH>` prints every table and view of one source, and `noetaxis query [--route] <PATH>... <SQL>` runs one read-only query on one SQLite database, one DuckDB database file, or one or more local files queried together under their file stems.
The CLI enables the core's `sqlite` and `duckdb` features.
A lone PostgreSQL URL gets a decision naming native PostgreSQL; since the PostgreSQL connector was built ([ADR 0009](0009-postgresql-connector.md)), the CLI also enables the `postgres` feature and runs that decision, which `crates/noetaxis-cli/tests/postgres.rs` tests against a real server.

### Limits after routing

`noetaxis query` takes five limit flags, defined in `crates/noetaxis-cli/src/limits.rs`: `--max-batch-rows`, `--max-rows` and `--statement-timeout-ms` set the `QueryOptions` that every engine takes, and `--duckdb-memory-limit` and `--duckdb-threads` set the session limits of embedded DuckDB ([ADR 0007](0007-embedded-duckdb.md)).
An invalid value is a usage error with exit status 2, reported before any source is detected or opened.
Which engine runs the query decides whether the DuckDB flags apply: when the decision names native SQLite or native PostgreSQL, either DuckDB flag is a one-line `error:` naming the flag and the engine, with exit status 1, before any connector is built.
A row limit that is hit leaves the allowed rows on stdout, reports the limit on stderr and exits with status 3, and a statement timeout reports it on stderr and exits with status 4, on every engine.
The router itself reads no limit: limits change neither the decision nor its reason.

## Trade-offs

The router is a pure function, so it is cheap to test and refuses before any I/O, but it can only decide from what a kind says; it cannot tell that a file is too large or a server unreachable.
Detection by content costs one read of up to 16 bytes per local file before routing, and the DuckDB magic is checked only against files the bundled engine wrote.
Refusing every mix but local files on DuckDB keeps each query in one engine with one containment story, at the cost of joins between a SQLite database and a CSV file, which wait for Phase 8.
The `Engine` enum is closed, so a new engine is a new variant and a new arm in every caller that maps it; that is a compile error, not a silent fallthrough.
Because the CLI enables the `duckdb` feature, every build of the CLI, including `cargo test --workspace` and `cargo clippy --all-targets`, now compiles DuckDB from C++ source.

## Limitations

- The router does not read connector capabilities, resource limits or cost; [overview.md](../architecture/overview.md) describes a router that will.
- No cross-source execution: a PostgreSQL source with local sources is refused until Phase 8, and so are a SQLite database with files, a DuckDB database file with files, and two databases.
- Detection knows only the SQLite header, the DuckDB magic at offset 8 as v2.0.1 writes it, and the three extensions; TSV, JSONL, compressed files, globs and directories are not sources.
- An empty file without a data extension goes to SQLite, as every path did before; what SQLite reports for it is not covered by a test.
- A PostgreSQL URL is named by its scheme, host and path only, so connection parameters such as `sslmode` do not appear in a decision or an error.
- A PostgreSQL URL with a `?` or `#` before its last `@` is named by its scheme alone, by design, so that no password is ever kept.
- Ctrl-C is not wired to cancellation in the CLI.

## Reversibility

The router is one module with three public items and one `Error` variant; replacing its rules changes `route.rs` and its tests, and no connector depends on it.
Moving detection out of the CLI, for example into a source registry, changes only how `SourceConfig`s are built; the router already takes configurations.
`SourceKind::DuckDb`, `SourceKind::Postgres`, `Error::Routing` and `Connector::from_configs` are public API of the core; removing them later is a breaking change, cheap now because only the CLI and tests use them.
Adding cross-source execution in Phase 8 replaces the refusal rows with a decision, and the refusal tests then change with it.

## Evidence

- Router unit tests, in `cargo test -p noetaxis-core --no-default-features` and listed by its `-- --list`: `route::tests::route_refuses_an_empty_target`, `route_refuses_postgres_with_a_file_as_cross_source`, `route_refuses_two_databases`, `route_refuses_sqlite_with_a_file`, `route_refuses_database_file_with_a_file`, `route_single_sqlite_source_runs_natively`, `route_one_file_runs_on_embedded_duckdb`, `route_several_files_run_together_on_embedded_duckdb`, `route_duckdb_database_file_runs_on_embedded_duckdb`, `route_lone_postgres_source_runs_natively`, `route_decision_prints_three_lines` and `route_refusal_names_sources_but_not_locations`; also `connector::tests::from_configs_default_opens_exactly_one_source` and `config::tests::kind_names_agree_in_every_form`.
- Detection unit tests, in `cargo test -p noetaxis-cli` (and `cargo test --workspace`): `source::tests::duckdb_magic_matches_the_committed_fixture`, `databases_are_detected_by_content`, `data_files_are_detected_by_extension_ignoring_case`, `an_empty_file_without_a_data_extension_is_sqlite`, `a_local_source_is_named_and_located_by_the_path_as_given`, `other_files_and_missing_paths_are_connection_errors` and `a_postgres_url_loses_its_userinfo_without_touching_the_file_system`, which covers a password in the userinfo and in the query string.
- CLI integration tests in `crates/noetaxis-cli/tests/routing.rs`, which spawn the built binary:
  - `route_on_the_sqlite_fixture_names_native_sqlite`, `route_on_two_csv_files_names_embedded_duckdb` and `route_on_a_duckdb_database_names_embedded_duckdb` run `query --route` with SQL that would fail (`SELECT * FROM no_such_table`), a write (`DELETE FROM users`) and a query that would run for hours, and assert exit 0, empty stderr, the printed decision, a finish within 10 seconds and unchanged source bytes;
  - `query_help_shows_the_route_flag`;
  - `a_postgres_url_with_a_local_file_is_refused_without_leaking_the_password` asserts, with and without `--route`, exit 1, an empty stdout, one `error:` line holding `out of scope` and `Phase 8`, no `s3cret`, and a finish within 10 seconds, against `postgres://user:s3cret@127.0.0.1:1/db` and URLs carrying `?password=s3cret` and `&password=s3cret`;
  - `a_lone_postgres_url_never_prints_its_password` runs `query`, `query --route` and `schema` on those URLs alone and asserts that neither stdout nor stderr contains `s3cret`;
  - `the_sqlite_fixture_with_a_csv_file_is_refused` asserts its own one-line error without Phase 8;
  - `a_sqlite_database_with_a_misleading_name_runs_on_sqlite` and `a_duckdb_database_with_a_misleading_name_runs_on_duckdb` copy the fixtures under misleading names and run `--route`, `query` and `schema`;
  - `a_file_of_no_known_kind_and_a_missing_csv_fail_naming_the_path`.
- CLI integration tests of the routed engines, in `crates/noetaxis-cli/tests/sources_schema.rs` and `sources_query.rs`: `schema_of_a_csv_file`, `schema_of_a_parquet_file`, `schema_of_a_json_file`, `schema_of_a_duckdb_database_lists_its_table_and_view`, `query_joins_two_csv_files_under_their_derived_names`, `query_reads_a_csv_file`, `query_reads_every_row_of_a_parquet_file_with_dates_booleans_and_null`, `query_reads_a_json_file`, `query_reads_a_table_and_a_view_of_a_duckdb_database`, `query_still_answers_on_the_sqlite_fixture`, `writes_to_data_files_are_refused` and `writes_to_a_duckdb_database_are_refused`.
- The limit flags after routing, in `crates/noetaxis-cli/tests/limits.rs`: `route_accepts_and_ignores_every_limit_flag`, `duckdb_limit_flags_are_refused_for_a_query_that_runs_on_sqlite` and `invalid_limit_values_are_usage_errors_before_any_source_is_opened`; `statement_timeout_stops_a_long_query_with_status_4` in `crates/noetaxis-cli/tests/postgres.rs` also refuses `--duckdb-threads` on a PostgreSQL URL before any connection is made; `target/debug/noetaxis query --help` lists the five limit flags and exit statuses 0 to 4.
- The connector side of a multi-source session, in `cargo test -p noetaxis-core --no-default-features --features duckdb`: `several_files_are_queried_together`, `colliding_file_names_are_config_errors`, `an_invalid_file_name_is_a_config_error` and `invalid_targets_are_config_errors` in `tests/duckdb.rs`; the containment of the new session shapes is recorded in the module documentation of `crates/noetaxis-core/src/duckdb.rs` and in [ADR 0007](0007-embedded-duckdb.md).
- The boundary: `grep -rnE '(duckdb|rusqlite)::' crates/noetaxis-core/src` finds engine crate paths only in `src/duckdb*` and `src/sqlite*`, and `cargo clippy -p noetaxis-core --no-default-features --all-targets -- -D warnings` builds the router with no engine.
- [ROADMAP.md](../../ROADMAP.md): Phase 2 (execution routing), Phase 8 (verification and federation) and the principle to run single-source queries in the source database.
