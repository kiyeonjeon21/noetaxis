# ADR 0009: Native PostgreSQL connector

Status: Accepted (2026-12-15)

## Context

`ROADMAP.md` places a native PostgreSQL connector in Phase 2, and the execution router of [ADR 0008](0008-execution-routing.md) already names native PostgreSQL as the engine for a `postgres://` source, with no connector to run it.
Recommendation 5 of [technology-evaluation.md](../architecture/technology-evaluation.md) proposes `tokio-postgres`, because it has an explicit cancel token, binary results on the extended-query path and a streaming `RowStream` (section 5).
The core's `Connector` and `Connection` traits are synchronous ([ADR 0004](0004-connector-strategy-adbc-deferred.md)), and the driver is asynchronous, so the connector has to decide how the two meet.
A PostgreSQL source is a remote server, unlike the SQLite and DuckDB sources, so the connector also has to decide on TLS, on where the password comes from and how it is kept out of output, and on how writes are refused when the server itself accepts them.
This ADR records those decisions: connection, TLS, read-only enforcement and discovery from the connector's first milestone, the row-to-Arrow type mapping, the session time zone, cancellation and the `noetaxis` CLI's use of the connector from its second, and the row limit and statement timeout that came with the query limits of every engine.
Memory, thread and other resource controls on the server are not part of it.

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
`noetaxis-cli` enables the feature, and has `tokio` and `tokio-postgres` as dev-dependencies only, through the same workspace pins: its PostgreSQL tests include the core's test support module `tests/postgres_support/mod.rs` by `#[path]`, and that module loads the fixture through a raw driver client.
The CLI's own code names neither crate.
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
- resource consumption: a query can read much, sort on disk or hold back vacuum; only its rows and its statement time can be bounded, see [Row limit and statement timeout](#row-limit-and-statement-timeout).

The module documentation lists the same items under "What a read-only transaction does not stop".

### Read-only role

Connect with a role that has only read privileges, `USAGE` on the schemas and `SELECT` on the tables it should see, so that the database's own permission checks are a third layer the connector cannot bypass.
The fixture creates such a role, `noetaxis_reader`, and the TLS, redaction and discovery tests connect with it (`discovery_lists_the_same_catalog_for_any_role`).

### Discovery and results

Discovery reads `pg_catalog` in one read-only, repeatable-read transaction that is rolled back, leaves out `information_schema` and every `pg_`-prefixed schema, sorts names with `COLLATE "C"`, returns identifiers exactly as stored, and reports column types as `format_type(atttypid, atttypmod)` text.
Query results follow the [type mapping](#type-mapping) below; a result column of a type outside it is `Error::Conversion` naming the column and type, decided from the prepared statement before any row is fetched.
Rows are fetched through a portal, at most `QueryOptions::max_batch_rows` per round trip (`Transaction::bind` and `Transaction::query_portal`, `tokio-postgres-0.7.19/src/transaction.rs`, lines 214 and 246).

### Type mapping

Every value is converted exactly or refused, never rounded, truncated or shifted.
The Arrow type of each result column is fixed from the prepared statement, before any row is fetched, by the column's PostgreSQL type, its `Kind` (`Simple`, `Enum`, `Array` or `Domain`, `postgres-types-0.2.15/src/lib.rs`, the `Kind` enum at line 380) and its type modifier (`Column::type_modifier`, public in `tokio-postgres-0.7.19/src/statement.rs`, line 114).
Every field is nullable, and SQL NULL is an Arrow null.
Where the Arrow type does not tell the PostgreSQL type, the field metadata holds it under the key `noetaxis.postgres.type`, exported as `noetaxis_core::postgres::POSTGRES_TYPE_METADATA_KEY`.
The module documentation of `src/postgres.rs` has the same table.

| PostgreSQL type | Arrow type | `noetaxis.postgres.type` | Refused values, read with `CAST(<column> AS text)` |
| --- | --- | --- | --- |
| `boolean` (`bool`) | `Boolean` | none | none |
| `smallint` (`int2`) | `Int16` | none | none |
| `integer` (`int4`) | `Int32` | none | none |
| `bigint` (`int8`) | `Int64` | none | none |
| `real` (`float4`) | `Float32`; `NaN`, `Infinity` and `-Infinity` are the IEEE 754 values | none | none |
| `double precision` (`float8`) | `Float64`; `NaN`, `Infinity` and `-Infinity` are the IEEE 754 values | none | none |
| `numeric(p, s)` with 1 <= p <= 38 and 0 <= s <= p | `Decimal128(p, s)` | none | `NaN` |
| `numeric` without a type modifier, or with p > 38, a negative scale or s > p | `Utf8`: the server's text, with exactly the value's display scale (`12.50`), or `NaN`, `Infinity`, `-Infinity` | `numeric` | none |
| `text` | `Utf8` | none | none |
| `character varying` (`varchar`) | `Utf8` | none | none |
| `character` (`bpchar`), padding kept | `Utf8` | none | none |
| `name` | `Utf8` | none | none |
| `bytea` | `Binary` | none | none |
| `date` | `Date32`, days since 1970-01-01 | none | `infinity`, `-infinity` |
| `time` (without time zone) | `Time64(Microsecond)` | none | `24:00:00` |
| `timestamp` (without time zone) | `Timestamp(Microsecond, None)`: the wall clock | none | `infinity`, `-infinity`, values after 294247-01-10 04:00:54.775807 |
| `timestamptz` (`timestamp with time zone`) | `Timestamp(Microsecond, Some("UTC"))`: the instant | none | `infinity`, `-infinity`, values after 294247-01-10 04:00:54.775807 UTC |
| `interval` | `Interval(MonthDayNano)`: the months, the days, and the microseconds times 1000 | none | `infinity`, `-infinity`, a time part beyond about 2562047 hours either way, whose nanoseconds overflow 64 bits |
| `uuid` | `Utf8`, lowercase and hyphenated | `uuid` | none |
| `json` | `Utf8`, the text as stored | `json` | none |
| `jsonb` | `Utf8`, the server's normalized text | `jsonb` | none |
| an enum type | `Utf8`, the label | the type's name, such as `order_status` | none |
| a one-dimensional array of a type above, such as `integer[]` | `List` of a nullable field named `item` with the element's Arrow type and metadata; a NULL array is a null list, a NULL element a null item | none on the list field, the element's on `item` | more than one dimension, a lower bound other than 1, and any element its type refuses |

`numeric` is split by its type modifier because `Decimal128` holds at most 38 digits at a fixed scale, while a `numeric` without a modifier, such as the result of `sum()`, `avg()` or arithmetic, holds any number of digits at a scale that varies by value.
Text keeps every such value exact and keeps aggregates usable, where `Decimal128` would have to refuse them; the metadata tells a consumer to read the text as a number.
`Infinity` and `-Infinity` cannot occur in a `numeric(p, s)` value, so only `NaN` is refused there: on the fixture server, `SELECT 'Infinity'::numeric(10,2)` fails with `numeric field overflow` and the detail `A field with precision 10, scale 2 cannot hold an infinite value`, as a manual check on 2026-12-15 showed, while `'NaN'::numeric(10,2)` is accepted.

A refused value is `Error::Conversion` whose `column` is the result column's name and whose message names the PostgreSQL type, the Arrow type, why the value has no exact Arrow value, and the cast that reads the column as text, `CAST(<column> AS text)`.
The column name in the cast is written as is when it is a plain lowercase identifier and in double quotes otherwise, such as `CAST("Unit Price" AS text)`.
The tests run the query again with that cast and assert the server's exact text for every refusal.

- **Domains.**
  A column of a domain type is read as the domain's base type, through any number of domains, with the type modifier the server reports for the column: a domain over `numeric(10,2)` is `Decimal128(10, 2)`.
  This is deliberate, because a domain only constrains its base type's values; the domain's name is not reported.
- **Array lower bounds.**
  PostgreSQL arrays may start at any index, such as `'[0:1]={1,2}'::integer[]`.
  An Arrow `List` has no lower bound, so an array whose lower bound is not 1 is refused rather than silently renumbered, and so is an array of more than one dimension.
- **Unsupported types.**
  Any other result column type is `Error::Conversion` naming the column and its PostgreSQL type, returned by `execute` before any row is fetched, with the same advice to cast the column to text.
  This covers, among others, `timetz`, `money`, the geometric types, `inet`, `cidr` and the other network types, `xml`, bit strings, ranges and multiranges, composite types and records, `oid` and the other system types, and arrays of any of them, whose message names the array type and its element type, such as `` `_point` (an array of `point`) ``.

The tests assert the Arrow type, the metadata and the exact values of every row, NULL included, against the fixture table `analytics.type_samples`, which has one column per mapped type but `name` (`every_mapped_type_has_its_arrow_type_metadata_and_exact_values`); `text_and_integer_columns_with_nulls_have_exact_schema_and_values` in `tests/postgres_query.rs` covers `name` through `current_user`, and `character` with its padding, and compare every decoded value with the server's own text of it (`every_value_matches_the_text_the_server_prints`).
`numerics_are_exact_decimals_exact_text_or_refused_with_a_cast` covers `numeric(10,2)`, a domain over it, both 38-digit limits of `Decimal128`, `sum()`, `avg()` and arithmetic without a type modifier, a value of more than 38 significant digits, a declared precision of 60, a negative scale, a scale above the precision, and `NaN` and both infinities, and asserts each refusal's column and cast and the text the cast reads.
`inexact_temporal_values_and_other_arrays_are_refused_with_a_cast_that_reads_them` covers each refused temporal value in the table, a two-dimensional array and an array starting at 0.
`unsupported_types_are_refused_naming_the_column_and_the_type` covers `point`, `money`, `xml`, `inet`, `int4range`, `timetz`, a record and arrays of `point` and of `int4range`.
`non_plain_types_stream_in_bounded_batches_with_exact_values` and `a_refusal_in_a_later_batch_is_the_last_item_and_the_connection_stays_usable` cover the new types under a small `max_batch_rows`.

### Decoding without a new dependency

No crate was added for decoding; values are read from the server's binary format by hand-written decoders in `src/postgres/decode.rs`.
The driver always asks for binary results: its `Bind` message passes `Some(1)` as the result format of every column (`tokio-postgres-0.7.19/src/query.rs`, line 324).
`postgres-types` 0.2.15 has no `FromSql` for `numeric` or `interval` in any of its modules, with or without a `with-*` feature (no file under its `src/` mentions `Type::NUMERIC` or `Type::INTERVAL` or accepts them), and its `FromSql` for `&[u8]` accepts only `bytea` (`postgres-types-0.2.15/src/lib.rs`, lines 692 to 697).
The connector therefore reads every value through one small `FromSql` wrapper that accepts every type and hands out the value's bytes as they arrived, and decodes them itself: big-endian floats, `numeric` (digit count, weight, sign, display scale and base-10000 digits), `date`, `time`, `timestamp` and `timestamptz` (shifted from the PostgreSQL epoch 2000-01-01 to the Unix epoch), `interval`, `uuid`, `json`, `jsonb` (a version byte 1, then the text), `bytea`, enum labels and the array header.
A driver `with-*` feature would have pinned `chrono`, `uuid` or `serde_json` for a few types and still left `numeric` and `interval` to decode by hand.
The decoders never panic: a value that is too short or malformed is `Error::Conversion` naming the column; unit tests `postgres::decode::tests::*` cover malformed input, and `every_value_matches_the_text_the_server_prints` checks them against the server.

### Session time zone

Every session starts with `-c TimeZone=UTC` in its startup options, beside the two read-only options, and `connect` fails with `Error::Connection` unless `current_setting('TimeZone')` then reads `UTC`, in the same connect-time check as the read-only settings (`SESSION_QUERY` in `src/postgres/worker.rs`).
The driver sets no time zone of its own: the startup parameters it sends are `client_encoding=UTF8`, the user, and the database, `options` and `application_name` when configured (`tokio-postgres-0.7.19/src/connect_raw.rs`, lines 138 to 148), so without the option the session would take the zone of the server, the database or the role.

The zone changes no Arrow value: a `timestamptz` arrives as the instant and becomes `Timestamp(Microsecond, Some("UTC"))`, and a `timestamp` arrives as the wall clock and becomes `Timestamp(Microsecond, None)`.
It fixes what the server computes from the session zone: the text of a `timestamptz` cast to text, such as the cast a refusal advises, and the instant of a `timestamp` or of a text without an offset converted to `timestamptz` in the query.
UTC matches the zone the `timestamptz` field carries, so that text and the Arrow value name the same clock.

Startup options take precedence over the defaults a role or database sets with `ALTER ROLE ... SET` or `ALTER DATABASE ... SET`, which is why the option, and not a recommendation to configure the role, fixes the zone.
`the_session_time_zone_is_utc_whatever_the_role_default` in `tests/postgres_types.rs` shows it: the fixture gives the role `noetaxis_reader` the default `TimeZone=Asia/Seoul`, which the test reads back from `pg_roles.rolconfig`, and a connector session of that role reports `UTC` through `SHOW TimeZone` and `current_setting('TimeZone')`.
The same test asserts the Arrow types and exact microseconds of a `timestamptz` and a `timestamp`, the server's text of both, the `timestamptz` in UTC, the same values when a query switches the zone to `America/New_York` with `set_config('TimeZone', ..., true)`, and `UTC` again in the next query, because the rollback that ends the query restores it.

### Cancellation

`Connection::cancel_handle` returns a `CancelHandle` built on the session's cancel token, taken from `Client::cancel_token` when the connection opens (`tokio-postgres-0.7.19/src/client.rs`, line 721).
The token holds the server process id and secret key of the session and its TLS mode, never the password; the connector keeps it with the socket address the session connected to, the host name and the session's TLS setup.

`CancelHandle::cancel` runs the request on a short-lived helper thread with its own current-thread runtime, and joins it.
It never goes through the connection's worker thread, which is busy with the query to cancel, and never enters a runtime of the calling thread, so it may be called from any thread, also while another thread waits on the query.
The helper connects to the same address and sends the request through `CancelToken::cancel_query_raw` with the session's TLS: in plain text for `sslmode=disable`, and over TLS with the same rustls configuration and certificate checks for `require` and `verify-full`.
The driver's own `cancel_query` (`tokio-postgres-0.7.19/src/cancel_query.rs`) opens the socket and calls `cancel_query_raw`, which writes the request, flushes and shuts down its sending side without waiting for the server (`tokio-postgres-0.7.19/src/cancel_query_raw.rs`).
The connector passes `cancel_query_raw` its own socket, whose shutdown then reads until the server closes the connection, as libpq's `PQcancel` waits, so the server has read the request by the time `cancel` returns.
A request that cannot connect or takes longer than 10 seconds is given up, and its outcome is not reported, because the server never says whether a request had an effect.

The interrupted statement fails with SQLSTATE 57014 (`query_canceled`), which is `Error::Cancelled`: from `execute` while the first batch is fetched, or as the last item of the stream while a later batch is.
The query's read-only transaction is rolled back as after any other error, and the connection stays usable; an interrupted discovery is `Error::Metadata` carrying SQLSTATE 57014.

Cancellation races with the work it targets, as in PostgreSQL itself:

- A request that arrives after the query finished has no effect on it.
- A request sent while the session runs nothing is ignored by the server, and because `cancel` waits for the server to close the request's connection, the request does not interrupt the session's next query; `idle_cancels_do_not_reach_the_next_query` sends 300 in a row per TLS mode, each followed by a query that must succeed.
- A request that arrives as a query ends can interrupt the `ROLLBACK` that ends its transaction, which would leave the transaction open in its failed state; the worker then rolls back again, up to three more times, so the next query starts afresh.

`a_running_query_is_cancelled_on_the_server_and_the_connection_stays_usable` starts `pg_sleep(60)` on one thread, cancels from another with `verify-full` and with `disable`, and asserts `Error::Cancelled` within 5 seconds, that a second connection no longer sees the query in `pg_stat_activity`, and that the cancelled connection runs another query.

### Row limit and statement timeout

The connector applies the two query limits of `QueryOptions`; the module documentation of `src/postgres.rs` specifies them under "Limits".

- `QueryOptions::max_rows`, when set, bounds the rows of the whole result: the stream yields exactly that many rows and then a final `Error::RowLimit` when the result has more, and a result with at most that many rows ends cleanly.
  The worker applies the limit itself instead of wrapping the stream in the core's `RowLimitStream`, so it never fetches or converts a row past the limit.
  No fetch asks the portal for more rows than the limit leaves, and after the last allowed row one more fetch of a single row only checks whether the result goes on, without converting it.
  A value past the limit that has no exact Arrow value therefore never fails a query whose allowed rows convert (`a_row_past_the_limit_is_never_converted`), and the worker then rolls the transaction back as after any query.
- `QueryOptions::statement_timeout`, when set, is the server's own `statement_timeout`: the worker sends `SET LOCAL statement_timeout = <ms>`, in whole milliseconds from 1 to 2147483647, inside the query's read-only transaction before the statement is prepared.
  The setting ends with the rollback, so it never stays on the session, and a query without a timeout sends no `SET`.
  The server times each fetch of `max_batch_rows` rows through the portal on its own, as `the_timeout_bounds_each_fetch_of_the_portal_not_the_whole_result` shows: the timeout bounds the server's time for one batch, not for the whole result, and neither the sum of several fetches nor the consumer's time between batches counts.
  The statement that runs past it fails with `Error::Timeout` carrying the configured timeout, from `execute` or as the last item of the stream, and the connection stays usable.

The server reports a statement timeout and a cancel request with the same SQLSTATE 57014.
For a query with a timeout, the message `canceling statement due to statement timeout` is `Error::Timeout` and `canceling statement due to user request` is `Error::Cancelled`; a message in another language, with the server's `lc_messages` set so, is `Error::Cancelled` when `CancelHandle::cancel` was called on this connection during the query, and `Error::Timeout` otherwise.
For a query without a timeout, SQLSTATE 57014 is always `Error::Cancelled`, as before.

An interrupt can also go unseen.
The driver's `prepare` returns on the statement's description and its `bind` on BindComplete, before the server has processed the Sync behind them (`tokio-postgres-0.7.19/src/prepare.rs`, lines 69 to 83, and `src/bind.rs`, lines 30 to 35), while a fetch reads up to ReadyForQuery (`src/query.rs`, line 358).
A statement timeout or a cancel request that fires in that window aborts the query's transaction with an error nobody reads, and the server refuses the next statement with SQLSTATE 25P02 (`in_failed_sql_transaction`).
Since the transaction holds only the query's own statements, and every other error is the reply to the statement that caused it, SQLSTATE 25P02 is read as that interrupt: `Error::Timeout` for a query with a timeout when no cancel request was sent, `Error::Cancelled` otherwise.
CI run 50463302541 (2026-12-19) showed the window: a query with a 200 ms timeout failed its first fetch with SQLSTATE 25P02 from `exec_execute_message`, which was reported as `Error::Query` before this rule.

### The `noetaxis` CLI

The CLI enables the core's `postgres` feature, and `noetaxis schema`, `noetaxis query` and `noetaxis query --route` accept a `postgres://` or `postgresql://` URL.
Detection in the CLI (`src/source.rs`, [ADR 0008](0008-execution-routing.md)) names such a source by its scheme, host and path only, dropping the userinfo and the query string, and with them the user, the password, `sslmode` and `sslrootcert`.
The connector is therefore built with `PostgresConnector::from_url`, named by the detected name and given the URL exactly as the user wrote it; `from_url` moves the password into a `Secret` and otherwise reads `PGPASSWORD`, so the password never has to be on the command line.
This is the one engine-specific constructor the CLI calls; discovery and queries then go through the `Connector` and `Connection` traits, as for SQLite and DuckDB.
`query --route` prints the decision without building a connector, so it never connects.
`--max-batch-rows`, `--max-rows` and `--statement-timeout-ms` reach the connector as `QueryOptions`: a row limit that is hit exits with status 3 and a statement timeout with status 4, and the help of `--statement-timeout-ms` says that on PostgreSQL the server times each fetch of `--max-batch-rows` rows on its own.
The DuckDB limit flags are refused for a PostgreSQL URL before any connection is made ([ADR 0008](0008-execution-routing.md)).
How the CLI prints each Arrow type the connector produces is documented in `crates/noetaxis-cli/src/query.rs`, and the tests in `crates/noetaxis-cli/tests/postgres.rs` run the built binary against the fixture server under the same skip-locally, fail-in-CI rule, through the core's support module.

### Server version and capabilities

`Connection::server_version` is a new default method of the engine-agnostic trait, returning `None`; the PostgreSQL connection returns the server's `server_version`, and its inherent `server_version_num` the numeric form, both read once at connect.
The capability report lists metadata discovery, query execution, result streaming and cancellation as supported; writes and multiple catalogs are unsupported.
The tests run against PostgreSQL 18.7 (`SHOW server_version` on the fixture server printed `18.7 (Debian 18.7-1.pgdg13+5)`), and `capabilities_match_behavior_and_the_server_version_is_reported` asserts the reported version against the live server and its major version 18.

### Fixture server and CI

The tests run against a real server, never a mock.
`scripts/postgres-fixture.sh` starts the pinned image `postgres:18.7` (locally its digest is `sha256:eb63372c1e05c755f55fa30cbd07aecc443676fc6c0fa90b9002d01537841e1a`) as a container it labels and names itself, publishes it on `127.0.0.1:54329` (`NOETAXIS_PG_PORT`) so it works while another server holds 5432, and never touches a container it did not create.
Its `enable-tls <container>` subcommand generates a test certificate authority and a server certificate naming `DNS:localhost` with `openssl` inside the container, installs them in the data directory, switches `ssl` on with `ALTER SYSTEM` and `pg_reload_conf()`, and copies the authority to `target/postgres-fixture/ca.crt`.
No certificate or key is committed.
The tests read `NOETAXIS_TEST_POSTGRES_URL` and `NOETAXIS_TEST_POSTGRES_CA`; with the URL unset they skip locally with a notice and fail when `CI` is set, so CI cannot pass by skipping.
The CLI's PostgreSQL tests follow the same rule through the same support module, so `cargo test --workspace` needs the variables under `CI` too; locally, run it as `bash scripts/postgres-fixture.sh run cargo test --workspace`.

The CI `rust` job runs the same image as a service container with the same password and database, a `pg_isready` health check over TCP and port 5432 published, then runs `enable-tls` on it by its `job.services.postgres.id` right after checkout, so nothing has to be mounted when the service starts.
Both the workspace `Test` step and the postgres-only test step get the two variables, pointing at the service container.
The pattern was checked locally on 2026-12-15 by running the image the way the service does (same environment and health check, published on another loopback port), running `enable-tls` on it by name, and running `tests/postgres_tls.rs` against it with `CI=true`, which passed all five tests.
On GitHub the pattern ran on 2026-12-15, on pull request #31 at commit c07fd86: the service started, `enable-tls` succeeded, and the workspace `Test` step and the postgres-only test step passed against it with `CI` set.

### Build time

This is a build measurement, not a test result, taken on 2026-12-15 on a 10-core Apple M5 with a new empty `CARGO_TARGET_DIR`, other processes running.
`cargo clippy -p noetaxis-core --no-default-features --features postgres --all-targets -- -D warnings` finished in 13.5 s, and `cargo test -p noetaxis-core --no-default-features --features postgres --no-run` right after it, on the same target directory, in 13.1 s; each compiled `aws-lc-sys` once.
Even several times that on a 4-vCPU runner fits the margin of the 30-minute timeout that [ADR 0007](0007-embedded-duckdb.md) set for the DuckDB build, so the timeout stays and no cache is added; ADR 0007 also records why the Rust CI jobs set `CARGO_BUILD_TARGET`.
Since the CLI enables the `postgres` feature, the workspace `Lint` and `Test` steps compile `aws-lc-sys` as well; no runner time has been measured for any of these steps.

## Trade-offs

One OS thread per connection costs a thread and a small runtime each, which is cheap for the few connections a session holds but would not scale to a pool; pooling is out of scope.
The synchronous traits stay as they are, at the cost of a channel hop per request and per batch.
Rustls with `aws-lc-rs` gives the same certificate checks on every platform and no system OpenSSL, at the cost of compiling AWS-LC's C code with the feature.
The `verify-full` default refuses a server with a self-signed certificate unless `sslrootcert` or `sslmode=require` says otherwise, which is stricter than libpq's `prefer`.
The client-side check is a keyword allowlist, not a parser: it refuses some harmless SQL, such as an unquoted column named `update`, which must be written `"update"`, and it accepts any single `SELECT`, which is why the server-side layer exists.
Every statement pays a `START TRANSACTION` and a `ROLLBACK` round trip, and a query with a statement timeout one more for its `SET LOCAL`.
Using the server's own `statement_timeout` stops the work where it runs and needs no timer on the client, at the cost of bounding each fetch rather than the whole result.
Applying the row limit in the worker costs one more single-row fetch after the last allowed row, in exchange for never converting a row the limit cuts off.
The binary decoders are code the connector owns instead of a dependency's, at the cost of keeping them correct; each is checked against the server's own text of the same value.
A `numeric` without a fitting type modifier is text, so a consumer that computes with it must parse it, in exchange for never losing a digit.
Refusing a value, rather than mapping it to a nearby one, fails a whole query for one `infinity` or `NaN`, and the cast to text is the way around it.
`cancel` blocks its caller until the server closed the request's connection, up to 10 seconds, so that an idle cancel cannot interrupt the next query.

## Limitations

- The statement timeout bounds each fetch of `max_batch_rows` rows, not the whole result, so a result fetched in several batches can run longer in total, and a smaller batch bound lets a slow result run longer still.
- No memory, temporary-file or other server resource limit is set; a query without a statement timeout runs until it ends, fails, hits its row limit or is cancelled through its `CancelHandle`.
- The `noetaxis` CLI does not wire Ctrl-C to the `CancelHandle`, so interrupting the CLI sends no cancel request.
- Types outside the [type mapping](#type-mapping), such as `timetz`, `money`, geometric, network, range, composite and `xml` types and arrays of them, are `Error::Conversion`, as are multi-dimensional arrays, arrays with a lower bound other than 1, and the refused values in the table; each must be cast to text in the query.
- A domain is reported as its base type, without its name.
- The session time zone's precedence over a role default is tested; over a database default (`ALTER DATABASE ... SET TimeZone`) it is not, and the connect-time check is what would catch a session whose zone is not `UTC`.
- `sslmode` is one of `disable`, `require` and `verify-full`; client certificates, `.pgpass`, service files, Unix sockets and multi-host URLs are not supported.
- The read-only transaction does not stop the effects listed above; a role with only read privileges is the remedy.
- The connect-time check of the session settings (the two read-only settings `on`, `TimeZone` `UTC`) is not tested against a server or proxy that drops startup options.
- No test calls the connector from inside an async runtime.
- The `aws-lc-sys` build on the runner is not measured on its own: on GitHub it is part of the workspace `Lint` step, which the DuckDB compile dominates ([ADR 0007](0007-embedded-duckdb.md), "Build time").

## Reversibility

The feature is off by default and no driver, TLS or runtime type leaves the module, so removing the connector is deleting the module, its tests, the fixture SQL and script, the feature, the five pins, the CI service and its three steps, and in the CLI the `Engine::Postgres` arm, the feature, the two dev-dependencies, `tests/postgres.rs` and the PostgreSQL cell formats.
Replacing the driver keeps the traits and the tests; only `src/postgres/` changes.
Switching the crypto provider to `ring` is a feature change in the root pins and one line in `src/postgres/tls.rs`, once a rustls release no longer deprecates it.
Changing the `sslmode` default to a weaker one would be a security regression and needs its own decision.
`Connection::server_version` is public API of the core with a default; removing it later is a breaking change.

## Evidence

- Tests, all in `cargo test -p noetaxis-core --no-default-features --features postgres` against the fixture server (`bash scripts/postgres-fixture.sh run cargo test -p noetaxis-core --no-default-features --features postgres`):
  - `tests/postgres_readonly.rs`: `every_forbidden_action_is_refused_before_execution`, `the_read_only_transaction_refuses_a_write_the_client_check_accepts`, `explain_of_a_statement_that_is_not_a_query_is_refused_before_execution`, `a_session_setting_changed_by_a_function_does_not_outlive_the_query`;
  - `tests/postgres_tls.rs`: `disable_connects_without_encryption`, `require_connects_encrypted_without_verifying_the_certificate`, `verify_full_connects_encrypted_with_the_test_authority` (which also covers the default), `verify_full_refuses_a_host_name_the_certificate_does_not_name`, `verify_full_refuses_a_certificate_from_an_untrusted_authority`;
  - `tests/postgres_redaction.rs`: `a_password_in_the_url_never_appears`, `a_password_from_an_injected_pgpassword_lookup_never_appears`, `a_password_from_the_process_pgpassword_is_used_and_never_appears`;
  - `tests/postgres_query.rs`: `text_and_integer_columns_with_nulls_have_exact_schema_and_values`, `max_batch_rows_bounds_every_batch`, `a_stream_dropped_early_leaves_the_connection_usable`, `capabilities_match_behavior_and_the_server_version_is_reported` (which asserts cancellation is supported and `cancel_handle` succeeds);
  - `tests/postgres_types.rs`: `every_mapped_type_has_its_arrow_type_metadata_and_exact_values`, `every_value_matches_the_text_the_server_prints`, `numerics_are_exact_decimals_exact_text_or_refused_with_a_cast`, `inexact_temporal_values_and_other_arrays_are_refused_with_a_cast_that_reads_them`, `the_session_time_zone_is_utc_whatever_the_role_default`, `unsupported_types_are_refused_naming_the_column_and_the_type`, `non_plain_types_stream_in_bounded_batches_with_exact_values`, `a_refusal_in_a_later_batch_is_the_last_item_and_the_connection_stays_usable`;
  - `tests/postgres_cancel.rs`: `a_running_query_is_cancelled_on_the_server_and_the_connection_stays_usable`, `a_cancel_while_the_stream_waits_for_rows_ends_the_stream_with_cancelled`, `idle_cancels_do_not_reach_the_next_query`, `cancels_racing_short_queries_never_leave_the_session_unusable`, `cancels_racing_discovery_never_leave_the_session_unusable`;
  - `tests/postgres_limits.rs`: `a_cut_off_result_yields_exactly_max_rows_then_the_row_limit`, `a_row_past_the_limit_is_never_converted`, `a_result_within_the_row_limit_ends_cleanly`, `a_statement_past_its_timeout_fails_with_the_timeout`, `a_timeout_does_not_leak_into_later_queries`, `the_timeout_bounds_each_fetch_of_the_portal_not_the_whole_result`, `a_cancel_under_a_long_timeout_is_still_a_cancellation`;
  - `tests/postgres_discovery.rs`: `discovery_matches_the_fixture_exactly`, `discovery_lists_the_same_catalog_for_any_role`, `a_quoted_mixed_case_table_and_column_keep_their_case`, `the_view_is_listed_with_its_columns`, `foreign_keys_name_the_referenced_table_and_columns`, `system_schemas_are_absent_and_an_empty_schema_is_listed`;
  - unit tests without a server: `postgres::readonly::tests::*`, `postgres::url::tests::*` (among them `every_supported_sslmode_is_read`, `an_unimplemented_sslmode_is_a_config_error_without_the_password`, `a_root_certificate_needs_verify_full`, `the_environment_password_is_read_only_from_pgpassword`, `debug_of_a_parsed_url_is_redacted`), `postgres::tls::tests::*`, `postgres::tests::*` (among them `the_url_password_takes_precedence_over_pgpassword` and `an_unimplemented_sslmode_is_refused_by_the_connector`), `postgres::decode::tests::*` (`numeric_text_matches_postgresql`, `numeric_decimal_is_exact_or_refused`, `malformed_numerics_are_refused`, `fixed_size_values_need_their_exact_length`, `texts_json_and_uuids`, `dates_times_and_timestamps_shift_to_the_unix_epoch`, `intervals_are_exact_or_refused`, `one_dimensional_arrays_starting_at_one_are_read`, `other_arrays_are_refused`) and `postgres::stream::tests::*` (`numeric_type_modifiers_choose_decimal128_or_text`, `simple_types_map_to_their_arrow_types`, `refusals_quote_names_that_need_it`, `lists_hold_null_arrays_and_null_elements`) and `postgres::worker::tests::*` (`no_fetch_asks_for_rows_past_the_row_limit`, `the_server_message_tells_a_timeout_from_a_cancel_request`, `only_a_refusal_in_a_failed_transaction_is_a_lost_interrupt`, `an_interrupt_is_a_timeout_only_with_a_timeout_and_without_a_cancel_request`, `the_statement_timeout_is_sent_in_whole_milliseconds`).
- CLI tests, in `cargo test --workspace` against the fixture server (`bash scripts/postgres-fixture.sh run cargo test --workspace`):
  - `crates/noetaxis-cli/tests/postgres.rs`: `schema_prints_the_fixture_for_both_schemes`, `query_prints_the_fixture_products_exactly`, `query_prints_every_mapped_type_losslessly`, `writes_are_refused_and_leave_the_table_unchanged`, `successful_commands_never_print_the_password`, `failing_commands_never_print_the_password`, `a_url_without_a_password_needs_pgpassword`, `max_rows_cuts_the_products_off_with_a_notice_and_status_3`, `statement_timeout_stops_a_long_query_with_status_4`;
  - `crates/noetaxis-cli/tests/routing.rs`: `route_on_a_postgres_url_names_native_postgres_without_connecting`, which needs no server;
  - unit tests of the cell formats in `crates/noetaxis-cli/src/query.rs`, among them `query::tests::decimals_keep_every_digit_of_their_scale`, `numeric_text_is_bare_and_other_tagged_text_is_a_literal`, `times_of_day_print_microseconds_only_when_not_zero`, `timestamps_are_iso_and_utc_instants_end_with_z`, `intervals_keep_months_days_and_nanoseconds_apart` and `lists_print_their_elements_by_the_same_rules`.
- Without the URL under `CI`: `env -u NOETAXIS_TEST_POSTGRES_URL CI=true cargo test -p noetaxis-core --no-default-features --features postgres` fails, naming `NOETAXIS_TEST_POSTGRES_URL`, and so does `env -u NOETAXIS_TEST_POSTGRES_URL CI=true cargo test -p noetaxis-cli`.
- Feature isolation: `cargo tree -p noetaxis-core --no-default-features -e normal`, and the same with `--features sqlite` and `--features duckdb`, list no `tokio`, `postgres` or `rustls` crate, and `--features postgres` lists `tokio-postgres v0.7.19`.
- Crate sources, relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` and read on 2026-12-15: every path cited above, including the `tokio-postgres-0.7.19` and `postgres-types-0.2.15` paths behind the type mapping, the session time zone and cancellation; the `postgres` 0.19.15 and `postgres-native-tls` 0.5.2 sources were fetched for this comparison only and are not dependencies.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 5: the crate comparison, versions and MSRVs, and the facts verified in this repository.
- The CI pattern check, the build measurement and the manual check of `numeric` infinities described above.

## Correction (2026-12-17)

"Threads and async callers" and "Limitations" above say that no test calls the connector from inside an async runtime.
That was true when this record was written, and no longer is.
The daemon's execution host now opens the PostgreSQL connector, runs its queries, reads its batches and calls its `CancelHandle` on blocking threads of a multi-thread Tokio runtime, through `tokio::task::spawn_blocking`, as "Threads and async callers" advises ([ADR 0016](0016-daemon-crate-boundary-and-process-model.md)).
The tests `postgres_runs_a_query_to_completion`, `postgres_streams_a_result_in_several_batches`, `postgres_cancels_a_running_query`, `postgres_cancels_a_query_between_batches` and `postgres_failed_executions_never_show_the_password` in `crates/noetaxis-daemon/tests/postgres.rs` do so from inside `#[tokio::test(flavor = "multi_thread")]` against the fixture server, with no nested-runtime panic (`bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon`).
They do not call the connector on a worker thread of the runtime, which would still block that thread, as the section says.
The decision above is unchanged.
