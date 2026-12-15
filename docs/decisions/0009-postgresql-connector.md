# ADR 0009: Native PostgreSQL connector

Status: Accepted (2026-12-15)

## Context

`ROADMAP.md` places a native PostgreSQL connector in Phase 2, and the execution router of [ADR 0008](0008-execution-routing.md) already names native PostgreSQL as the engine for a `postgres://` source, with no connector to run it.
Recommendation 5 of [technology-evaluation.md](../architecture/technology-evaluation.md) proposes `tokio-postgres`, because it has an explicit cancel token, binary results on the extended-query path and a streaming `RowStream` (section 5).
The core's `Connector` and `Connection` traits are synchronous ([ADR 0004](0004-connector-strategy-adbc-deferred.md)), and the driver is asynchronous, so the connector has to decide how the two meet.
A PostgreSQL source is a remote server, unlike the SQLite and DuckDB sources, so the connector also has to decide on TLS, on where the password comes from and how it is kept out of output, and on how writes are refused when the server itself accepts them.
This ADR records those decisions for the first milestone of the connector: connection, TLS, read-only enforcement, discovery and plain-type queries.
The full row-to-Arrow type mapping, cancellation, resource limits and the CLI integration are later work.

## Alternatives

### Driver

- **`sqlx` with PostgreSQL.**
  Its server-side query cancellation is not verified, and its MSRV is 1.94.0, above the workspace's 1.89 ([technology-evaluation.md](../architecture/technology-evaluation.md) section 5).
- **The ADBC PostgreSQL driver.**
  It is a C/C++ shared library with no crates.io packaging, which [ADR 0004](0004-connector-strategy-adbc-deferred.md) deferred for its packaging cost.
- **An Arrow-native PostgreSQL reader crate.**
  None is maintained, standalone and on Arrow 60: `connectorx` is on Arrow 56, `pgpq` writes rather than reads, and `datafusion-table-providers-postgres` brings DataFusion along ([technology-evaluation.md](../architecture/technology-evaluation.md) section 5).
- **The synchronous `postgres` wrapper 0.19.15.**
  It would fit the synchronous traits without a thread of the connector's own.
  Its `Config::connect` builds a current-thread tokio runtime and calls `block_on` on the calling thread (`postgres-0.19.15/src/config.rs`, lines 460 to 465), and every later call of its `Client` blocks on that runtime through `Connection::block_on` (`postgres-0.19.15/src/connection.rs`, lines 51 to 66).
  tokio refuses `block_on` on a thread that already drives a runtime with the panic "Cannot start a runtime from within a runtime" (`tokio-1.54.2/src/runtime/context/runtime.rs`, line 69).
  So a caller on a thread of an async runtime, which `noetaxisd` will be, would panic, and that is a panic on a production path the code rules forbid.
- **`tokio-postgres` 0.7.19 driven on a dedicated thread.**
  This is the chosen option.

### TLS

- **`postgres-native-tls` 0.5.2** wraps `native-tls`, which links OpenSSL on every target that is neither Windows nor Apple, Security.framework on Apple targets and SChannel on Windows (`native-tls-0.2.18/Cargo.toml`, the `target.'cfg(...)'.dependencies` tables).
  The certificate checks would then differ by platform, and a Linux build would need the system OpenSSL headers and library.
- **`tokio-postgres-rustls` 0.14.0** uses rustls on every platform, passes the URL's host name to rustls as the `ServerName` to verify (`tokio-postgres-rustls-0.14.0/src/lib.rs`, line 70), and selects the crypto provider through its `aws-lc-rs` or `ring` feature (`tokio-postgres-rustls-0.14.0/Cargo.toml`, `[features]`).
  This is the chosen option.

For the crypto provider, the plan proposed `ring`, because it builds without CMake.
rustls 0.23.49 marks `rustls::crypto::ring::default_provider` deprecated since 0.23.48, "no support for post-quantum algorithms" (`rustls-0.23.49/src/crypto/ring/mod.rs`, line 32), so calling it would be a warning the lint rules do not allow to suppress.
The connector therefore uses `aws-lc-rs`.
`aws-lc-sys` 0.48.0 builds its C code with the `cc` crate unless a FIPS build, a no-assembly build, a sanitizer, required bindgen or `AWS_LC_SYS_CMAKE_BUILDER` asks for CMake (`aws-lc-sys-0.48.0/builder/main.rs`, lines 865 to 898), and it ships `cc` build descriptions for Linux x86_64 and Apple targets (`aws-lc-sys-0.48.0/builder/cc_builder/linux_x86_64.rs`, `apple_aarch64.rs`).
The local build in this repository used the `cc` path: its `target/debug/build/aws-lc-sys-*/out` directory holds the `cc` crate's hash-prefixed object files and no `CMakeCache.txt`.
The development machine has CMake installed, so that build does not prove CMake is unnecessary, and the GitHub runner build is not verified by a CI run.

### Client-side read-only check

- **`sqlparser`** would parse the statement, but its dialect is not PostgreSQL's own parser, and a full parser is a dependency chosen for later phases, not for a keyword check.
- **A hand-written lexer and allowlist** only has to know where quoted text and comments start and end, and which leading keywords are allowed.
  This is the chosen option, with the server-side layer behind it for whatever the lexer accepts.

## Choice

### Driver and pins

The root manifest pins, once each in `[workspace.dependencies]`:

| Crate | Pin | Features |
| --- | --- | --- |
| `tokio-postgres` | `0.7.19` | `default-features = false`, `runtime` |
| `tokio` | `1.54.2` | `default-features = false`, `rt`, `net`, `time` |
| `tokio-postgres-rustls` | `0.14.0` | `default-features = false`, `aws-lc-rs` |
| `rustls` | `0.23.49` | `default-features = false`, `aws_lc_rs`, `std`, `tls12` |
| `webpki-roots` | `1.0.12` | `default-features = false` |

`noetaxis-core` depends on all five only through its `postgres` feature, which is off by default, and `log` is a new dev-dependency for the redaction tests.
`Cargo.lock` resolves them to exactly these versions, with `aws-lc-rs` 1.20.0 and `aws-lc-sys` 0.48.0.
The MSRVs are 1.85 for `tokio-postgres` and `tokio` and 1.71 for `rustls` and `webpki-roots` (the `rust-version` field of each crate's `Cargo.toml` under `~/.cargo/registry`), all below the workspace's 1.89.

The connector is the module `noetaxis_core::postgres` (`src/postgres.rs` and `src/postgres/`), whose module documentation is the specification of the URL, the password sources, TLS, the read-only layers, query results, discovery, threads and capabilities.
No driver, TLS or runtime type appears outside the module.

### Threads and async callers

Each `PostgresConnection` owns one dedicated OS thread (`src/postgres/worker.rs`).
That thread builds its own current-thread tokio runtime, connects, spawns the driver's connection task on it, and serves requests until the connection is dropped.
The trait methods only send a request over a standard channel and wait for the answer on a standard channel, so the calling thread never enters a runtime and no `block_on` ever runs on it.
Result batches come back over a rendezvous `sync_channel`: the worker fetches the next batch only after the stream handed out the previous one, and dropping the stream makes the worker roll back and stop fetching.

This keeps a caller's async runtime from panicking, but it does not make the calls non-blocking: a trait method blocks its calling thread while it waits, as any synchronous call does.
An async caller should therefore call the connector from a blocking task, such as tokio's `spawn_blocking`, so that its runtime threads stay free to drive other tasks; the module documentation says so under "Threads and async callers".
No test calls the connector from inside an async runtime; the claim rests on the code path in `src/postgres/worker.rs`, where every `block_on` is on the worker's own runtime.

### Configuration and password sources

A source is a `postgres://` or `postgresql://` URL, parsed by hand in `src/postgres/url.rs`, so that the password never passes through a string the driver parses.
`PostgresConnector::from_url` moves the password into the `Secret` credential of the `SourceConfig` and stores the URL without it as the location; `Connector::from_config` refuses a location that still holds a password with `Error::Config` on `location`.
The password comes from the URL (its userinfo or its `password` parameter) or the configuration's credential, and otherwise from `PGPASSWORD`, read once when the connector is built; an empty password counts as none, and `.pgpass` and service files are not read.
`PostgresConnector::from_url_with_env` takes the environment lookup as a function, so a test supplies `PGPASSWORD` without `unsafe` changes to the process environment.
The password is handed to the driver's `Config::password` builder when a connection opens, and errors name the target as `host:port/database`.
`tokio_postgres::Config` also redacts the password in its own `Debug` output (`tokio-postgres-0.7.19/src/config.rs`, `impl fmt::Debug for Config` with a `Redaction` value, lines 765 to 777), but the connector does not rely on that: no type of the module derives `Debug` over the driver configuration.

### TLS and `sslmode`

| `sslmode` | Driver mode | Encrypted | Server certificate |
| --- | --- | --- | --- |
| `disable` | `SslMode::Disable` with no TLS connector | no | not used |
| `require` | `SslMode::Require` | yes, or the connection fails | any certificate is accepted, as libpq does in this mode; the handshake still proves the server holds the certificate's key |
| `verify-full` (the default) | `SslMode::Require` | yes, or the connection fails | the chain must lead to a trusted authority, from the PEM file `sslrootcert` or else `webpki-roots`, and the certificate must name the URL's host |

Without `sslmode`, the mode is `verify-full`, so a URL that says nothing never connects without encryption or to a server it cannot verify.
This differs from both libpq and the driver, whose default is `prefer` (`tokio-postgres-0.7.19/src/config.rs`, line 256, `ssl_mode: SslMode::Prefer`), which falls back to plain text when the server declines TLS (`tokio-postgres-0.7.19/src/connect_tls.rs`, lines 22 to 47).
Any other value, including `prefer`, `allow`, `verify-ca` and a misspelling, is `Error::Config` naming `sslmode`, never a weaker mode, and `sslrootcert` with `disable` or `require` is `Error::Config` as well, because libpq would then verify the authority, which is `verify-ca`.
The driver's `Require` refuses a server that answers the TLS request with anything but `S` (`tokio-postgres-0.7.19/src/connect_tls.rs`, lines 41 to 44), and certificate and host-name verification is rustls's, configured per mode in `src/postgres/tls.rs`.
The provider is passed to every rustls configuration explicitly, so building one never depends on a process-wide default provider.

### Read-only access

Writes are refused in two independent layers.

1. **The client-side check** (`src/postgres/readonly.rs`) runs in `Connection::execute` before anything is sent to the worker.
   A lexer reads the SQL as PostgreSQL does with `standard_conforming_strings` on: `--` and nested `/* */` comments, `'...'`, `E'...'` and `U&'...'` strings, `"quoted identifiers"`, dollar-quoted strings and `$1` parameters, so nothing inside them counts.
   The SQL must hold exactly one statement, which starts with `SELECT`, `WITH`, `VALUES`, `TABLE`, `SHOW` or `EXPLAIN` (without `ANALYZE`), and holds no unquoted `INSERT`, `UPDATE`, `DELETE`, `MERGE` or `INTO`.
   An `EXPLAIN` must explain a query: after its optional parenthesized option list and the legacy words `ANALYZE`, `ANALYSE` and `VERBOSE`, the explained statement starts with `SELECT`, `WITH`, `VALUES`, `TABLE` or an opening parenthesis, and its option list holds no quoted identifier, because PostgreSQL reads `("analyze")` and `(U&"analyze")` as the `ANALYZE` option.
   A trailing `;` is accepted, and only the statement before it is sent.
   A refusal is `Error::ReadOnly`.
2. **The server-side layer.**
   Every session starts with the options `-c default_transaction_read_only=on -c standard_conforming_strings=on`, and `connect` fails with `Error::Connection` unless the server reports both as `on`.
   Every query and every discovery runs in its own `START TRANSACTION READ ONLY` (`tokio-postgres-0.7.19/src/transaction_builder.rs`, `start`, lines 65 to 93, builds that text from `read_only(true)`), and the transaction is always rolled back.
   The server's refusal of a write, SQLSTATE 25006, surfaces as `Error::ReadOnly` carrying the SQLSTATE and the server's message.

Which layer refuses which action:

| Action | Client-side check | Server-side layer | Tests |
| --- | --- | --- | --- |
| `INSERT`, `UPDATE`, `DELETE`, DDL (`CREATE`, `ALTER`, `DROP`, `TRUNCATE`), `COPY ... FROM`, `SET`, a second statement such as `SELECT 1; DELETE ...` | Refuses with `Error::ReadOnly` before sending | Not reached | `every_forbidden_action_is_refused_before_execution` in `tests/postgres_readonly.rs`, which also asserts unchanged row counts; `postgres::readonly::tests::statements_outside_the_allowlist_are_refused` and `a_second_statement_is_refused` |
| A data-modifying `WITH`, `SELECT ... INTO`, `SELECT ... FOR UPDATE` | Refuses | Not reached | `postgres::readonly::tests::a_data_modifying_with_is_refused`, `select_into_and_row_locks_are_refused` |
| A write behind a leading comment, `EXPLAIN ANALYZE`, unterminated quoted text | Refuses | Not reached | `postgres::readonly::tests::a_write_behind_a_leading_comment_is_refused`, `explain_analyze_is_refused`, `unterminated_text_is_refused` |
| `EXPLAIN` with a quoted option name such as `("analyze")` or `(U&"analyze")`, and `EXPLAIN` of anything but a query (`CREATE TABLE ... AS`, `CREATE MATERIALIZED VIEW`, `REFRESH MATERIALIZED VIEW`, `EXECUTE`, `DECLARE`) whatever its options | Refuses | Not reached; it would not refuse `EXPLAIN ANALYZE` of `CREATE TABLE ... AS` (see below) | `explain_of_a_statement_that_is_not_a_query_is_refused_before_execution` in `tests/postgres_readonly.rs`, which asserts the client check's message and no SQLSTATE; `postgres::readonly::tests::explain_analyze_is_refused` |
| A `SELECT` calling a function that inserts, `nextval` on a sequence | Accepts, it is a single SELECT | Refuses with SQLSTATE 25006, surfaced as `Error::ReadOnly` | `the_read_only_transaction_refuses_a_write_the_client_check_accepts`, which also asserts `default_transaction_read_only` and `transaction_read_only` are `on` and the data and sequence are unchanged |
| `SELECT set_config('default_transaction_read_only', 'off', false)` | Accepts | Runs; the rollback that ends the query undoes it | `a_session_setting_changed_by_a_function_does_not_outlive_the_query` |

The lexer's quoting rules are proven by `postgres::readonly::tests::semicolons_and_keywords_inside_string_literals_are_text`, `a_backslash_does_not_escape_a_quote_in_a_standard_string`, `quoted_identifiers_are_never_keywords`, `dollar_quoted_text_is_text`, `comments_are_skipped`, `a_trailing_semicolon_ends_the_statement_and_is_not_sent` and `a_lone_dollar_and_parameters_are_not_quotes`.

### What a read-only transaction does not stop

A read-only transaction refuses writes to the database's tables and sequences, but not every effect:

- functions with effects outside the transaction, such as `dblink` or a foreign data wrapper writing to another server, an untrusted procedural language, or file and program access of a privileged role;
- `EXPLAIN ANALYZE` of `CREATE TABLE ... AS`: PostgreSQL 18.7 creates and fills the table inside a `START TRANSACTION READ ONLY`, and only the rollback removes it, as `explain_of_a_statement_that_is_not_a_query_is_refused_before_execution` in `tests/postgres_readonly.rs` shows on a raw driver session (the table exists inside the transaction and not after its rollback); the client-side check therefore lets `EXPLAIN` explain only a query;
- advisory locks: a session-level `pg_advisory_lock` taken inside a read-only transaction is still held after its rollback, as a manual check on the fixture server showed (`START TRANSACTION READ ONLY; SELECT pg_advisory_lock(424242); ROLLBACK;` then `pg_locks` held one advisory lock for the session);
- session settings changed by a function, for the rest of the query that changes them;
- resource consumption: a query can run long, read much, sort on disk or hold back vacuum, and the connector has no time or row limit yet.

The module documentation lists the same items under "What a read-only transaction does not stop".

### Read-only role

Connect with a role that has only read privileges, `USAGE` on the schemas and `SELECT` on the tables it should see, so that the database's own permission checks are a third layer the connector cannot bypass.
The fixture creates such a role, `noetaxis_reader`, and the TLS, redaction and discovery tests connect with it (`discovery_lists_the_same_catalog_for_any_role`).

### Discovery and results

Discovery reads `pg_catalog` in one read-only, repeatable-read transaction that is rolled back, leaves out `information_schema` and every `pg_`-prefixed schema, sorts names with `COLLATE "C"`, returns identifiers exactly as stored, and reports column types as `format_type(atttypid, atttypmod)` text.
Query results map `boolean`, `smallint`, `integer`, `bigint`, `text`, `character varying`, `character` and `name` to Arrow; any other result column type is `Error::Conversion` naming the column and type, decided from the prepared statement before any row is fetched.
Rows are fetched through a portal, at most `QueryOptions::max_batch_rows` per round trip (`Transaction::bind` and `Transaction::query_portal`, `tokio-postgres-0.7.19/src/transaction.rs`, lines 214 and 246).

### Server version and capabilities

`Connection::server_version` is a new default method of the engine-agnostic trait, returning `None`; the PostgreSQL connection returns the server's `server_version`, and its inherent `server_version_num` the numeric form, both read once at connect.
The capability report lists metadata discovery, query execution and result streaming as supported; cancellation, writes and multiple catalogs are unsupported, and `cancel_handle` returns `Error::Unsupported`.
The tests run against PostgreSQL 18.7 (`SHOW server_version` on the fixture server printed `18.7 (Debian 18.7-1.pgdg13+5)`), and `capabilities_match_behavior_and_the_server_version_is_reported` asserts the reported version against the live server and its major version 18.

### Fixture server and CI

The tests run against a real server, never a mock.
`scripts/postgres-fixture.sh` starts the pinned image `postgres:18.7` (locally its digest is `sha256:eb63372c1e05c755f55fa30cbd07aecc443676fc6c0fa90b9002d01537841e1a`) as a container it labels and names itself, publishes it on `127.0.0.1:54329` (`NOETAXIS_PG_PORT`) so it works while another server holds 5432, and never touches a container it did not create.
Its `enable-tls <container>` subcommand generates a test certificate authority and a server certificate naming `DNS:localhost` with `openssl` inside the container, installs them in the data directory, switches `ssl` on with `ALTER SYSTEM` and `pg_reload_conf()`, and copies the authority to `target/postgres-fixture/ca.crt`.
No certificate or key is committed.
The tests read `NOETAXIS_TEST_POSTGRES_URL` and `NOETAXIS_TEST_POSTGRES_CA`; with the URL unset they skip locally with a notice and fail when `CI` is set, so CI cannot pass by skipping.

The CI `rust` job runs the same image as a service container with the same password and database, a `pg_isready` health check over TCP and port 5432 published, then runs `enable-tls` on it by its `job.services.postgres.id` right after checkout, so nothing has to be mounted when the service starts.
The pattern was checked locally on 2026-12-15 by running the image the way the service does (same environment and health check, published on another loopback port), running `enable-tls` on it by name, and running `tests/postgres_tls.rs` against it with `CI=true`, which passed all five tests.
It is not proven by a live CI run: the workflow has not run with these steps.

### Build time

This is a build measurement, not a test result, taken on 2026-12-15 on a 10-core Apple M5 with a new empty `CARGO_TARGET_DIR`, other processes running.
`cargo clippy -p noetaxis-core --no-default-features --features postgres --all-targets -- -D warnings` finished in 13.5 s, and `cargo test -p noetaxis-core --no-default-features --features postgres --no-run` right after it, on the same target directory, in 13.1 s; each compiled `aws-lc-sys` once.
Even several times that on a 4-vCPU runner fits the margin of the 30-minute timeout that [ADR 0007](0007-embedded-duckdb.md) set for the DuckDB build, so the timeout stays and no cache is added.

## Trade-offs

One OS thread per connection costs a thread and a small runtime each, which is cheap for the few connections a session holds but would not scale to a pool; pooling is out of scope.
The synchronous traits stay as they are, at the cost of a channel hop per request and per batch.
Rustls with `aws-lc-rs` gives the same certificate checks on every platform and no system OpenSSL, at the cost of compiling AWS-LC's C code with the feature.
The `verify-full` default refuses a server with a self-signed certificate unless `sslrootcert` or `sslmode=require` says otherwise, which is stricter than libpq's `prefer`.
The client-side check is a keyword allowlist, not a parser: it refuses some harmless SQL, such as an unquoted column named `update`, which must be written `"update"`, and it accepts any single `SELECT`, which is why the server-side layer exists.
Every statement pays a `START TRANSACTION` and a `ROLLBACK` round trip.

## Limitations

- Only plain types are mapped to Arrow (`boolean`, the three integer types and the text types); numeric, date and time, `uuid`, `json`, arrays, enums, `bytea` and other types are `Error::Conversion` until the full type mapping is built.
- Cancellation through the server's cancel token, statement timeouts and row limits are not built; `cancel_handle` returns `Error::Unsupported`.
- The `noetaxis` CLI does not open PostgreSQL sources yet; it gains them in a later milestone.
- `sslmode` is one of `disable`, `require` and `verify-full`; client certificates, `.pgpass`, service files, Unix sockets and multi-host URLs are not supported.
- The read-only transaction does not stop the effects listed above; a role with only read privileges is the remedy.
- The check that the session settings are `on` at connect is not tested against a server or proxy that drops startup options.
- No test calls the connector from inside an async runtime.
- The CI service container and `enable-tls` step have not run in GitHub Actions, and the `aws-lc-sys` build on the runner is not measured.

## Reversibility

The feature is off by default and no driver, TLS or runtime type leaves the module, so removing the connector is deleting the module, its tests, the fixture SQL and script, the feature, the five pins, the CI service and its three steps.
Replacing the driver keeps the traits and the tests; only `src/postgres/` changes.
Switching the crypto provider to `ring` is a feature change in the root pins and one line in `src/postgres/tls.rs`, once a rustls release no longer deprecates it.
Changing the `sslmode` default to a weaker one would be a security regression and needs its own decision.
`Connection::server_version` is public API of the core with a default; removing it later is a breaking change.

## Evidence

- Tests, all in `cargo test -p noetaxis-core --no-default-features --features postgres` against the fixture server (`bash scripts/postgres-fixture.sh run cargo test -p noetaxis-core --no-default-features --features postgres`):
  - `tests/postgres_readonly.rs`: `every_forbidden_action_is_refused_before_execution`, `the_read_only_transaction_refuses_a_write_the_client_check_accepts`, `explain_of_a_statement_that_is_not_a_query_is_refused_before_execution`, `a_session_setting_changed_by_a_function_does_not_outlive_the_query`;
  - `tests/postgres_tls.rs`: `disable_connects_without_encryption`, `require_connects_encrypted_without_verifying_the_certificate`, `verify_full_connects_encrypted_with_the_test_authority` (which also covers the default), `verify_full_refuses_a_host_name_the_certificate_does_not_name`, `verify_full_refuses_a_certificate_from_an_untrusted_authority`;
  - `tests/postgres_redaction.rs`: `a_password_in_the_url_never_appears`, `a_password_from_an_injected_pgpassword_lookup_never_appears`, `a_password_from_the_process_pgpassword_is_used_and_never_appears`;
  - `tests/postgres_query.rs`: `text_and_integer_columns_with_nulls_have_exact_schema_and_values`, `max_batch_rows_bounds_every_batch`, `a_stream_dropped_early_leaves_the_connection_usable`, `capabilities_match_behavior_and_the_server_version_is_reported`;
  - `tests/postgres_discovery.rs`: `discovery_matches_the_fixture_exactly`, `discovery_lists_the_same_catalog_for_any_role`, `a_quoted_mixed_case_table_and_column_keep_their_case`, `the_view_is_listed_with_its_columns`, `foreign_keys_name_the_referenced_table_and_columns`, `system_schemas_are_absent_and_an_empty_schema_is_listed`;
  - unit tests without a server: `postgres::readonly::tests::*`, `postgres::url::tests::*` (among them `every_supported_sslmode_is_read`, `an_unimplemented_sslmode_is_a_config_error_without_the_password`, `a_root_certificate_needs_verify_full`, `the_environment_password_is_read_only_from_pgpassword`, `debug_of_a_parsed_url_is_redacted`), `postgres::tls::tests::*` and `postgres::tests::*` (among them `the_url_password_takes_precedence_over_pgpassword` and `an_unimplemented_sslmode_is_refused_by_the_connector`).
- Without the URL under `CI`: `env -u NOETAXIS_TEST_POSTGRES_URL CI=true cargo test -p noetaxis-core --no-default-features --features postgres` fails, naming `NOETAXIS_TEST_POSTGRES_URL`.
- Feature isolation: `cargo tree -p noetaxis-core --no-default-features -e normal`, and the same with `--features sqlite` and `--features duckdb`, list no `tokio`, `postgres` or `rustls` crate, and `--features postgres` lists `tokio-postgres v0.7.19`.
- Crate sources, relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` and read on 2026-12-15: every path cited above; the `postgres` 0.19.15 and `postgres-native-tls` 0.5.2 sources were fetched for this comparison only and are not dependencies.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 5: the crate comparison, versions and MSRVs, and the facts verified in this repository.
- The CI pattern check and the build measurement described above.
