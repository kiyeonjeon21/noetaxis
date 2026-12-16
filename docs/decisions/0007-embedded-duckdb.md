# ADR 0007: Embedded DuckDB for local files

Status: Accepted (2026-12-15), amended by [ADR 0008](0008-execution-routing.md); see [Amendment](#amendment-2026-12-15)

## Context

`ROADMAP.md` places DuckDB and local files in Phase 2 and says to use DuckDB for local data and cross-source work, but not as a gateway for a single-source query.
Recommendation 6 of [technology-evaluation.md](../architecture/technology-evaluation.md) proposes the `duckdb` crate with a tilde pin and leaves two questions open: whether to compile DuckDB from source (`bundled`) or download a prebuilt library, and what a `bundled` build costs, which had not been measured.
The core already has the `Connector` and `Connection` traits (ADR 0004) and one read-only SQLite connector behind an off-by-default `sqlite` feature, with two read-only layers.
A file connector has a wider surface than SQLite: SQL given to DuckDB can name other local files and `http`, `https` and `s3` paths, write files with `COPY` and `EXPORT DATABASE`, attach database files, install and load extensions, and change settings, and each of these has to be refused.
This ADR records how the first DuckDB connector is built, how its session is contained, and what that costs at build time.

## Alternatives

### Prebuilt download (the crate's default features)

The `duckdb` crate's default features forward to `libduckdb-sys`'s defaults, which include `download-lib`: the build script downloads a pinned prebuilt DuckDB shared library and links it dynamically ([technology-evaluation.md](../architecture/technology-evaluation.md) section 2).
It compiles no C++, so it avoids the build cost measured below.
It is rejected for two reasons.
The build needs the network, and it pulls `ureq` and `rustls` into the build script, so a build is no longer reproducible from the crate sources alone.
The library is linked dynamically, so every binary that enables the feature has to ship and find a shared library next to it, the same kind of packaging cost that ADR 0004 weighed against ADBC's shared-library drivers.

### A system library through `DUCKDB_LIB_DIR`

This links whatever DuckDB the host has, so the engine version would no longer be the one the tilde pin selects, and the containment settings below would be tested against one version and run against another.

### `bundled` through the `parquet` and `json` features

This is the chosen option.

## Choice

The root manifest pins `duckdb = { version = "~1.20001", default-features = false, features = ["parquet", "json"] }`, and `noetaxis-core` depends on it only through its `duckdb` feature, which is off by default; `noetaxis-cli` enables it since [ADR 0008](0008-execution-routing.md).
In `libduckdb-sys` 1.20001.0 the `parquet` and `json` features each imply `bundled`, so DuckDB v2.0.1 is compiled from the C++ sources inside the crate with the `cc` crate, and the Parquet and JSON readers are linked into the library.
`default-features = false` drops `download-lib`, so nothing is downloaded at build time.

The connector is the module `noetaxis_core::duckdb` (`src/duckdb.rs`, `src/duckdb/stream.rs`), whose module documentation is the specification.
A session is either one or more `.csv`, `.parquet` or `.json` files queried together, or exactly one DuckDB database file, opened through `Connector::from_configs` ([ADR 0008](0008-execution-routing.md)).
Each data file is read through an explicitly named reader function chosen by its extension and exposed as one view named after its file stem; two stems that are equal compared ASCII case-insensitively, and a stem that is not a plain identifier, are `Error::Config`, never a renamed or replaced view.
A DuckDB database file is opened in place with `access_mode` set to `READ_ONLY`, whatever its extension, and its stored tables and views answer under their own names.
`execute` refuses anything but a single SELECT with `Error::ReadOnly` before `prepare` is called, using DuckDB's own parser through `json_serialize_sql`, because `prepare` in `duckdb` 1.20001.0 runs every statement but the last of a multi-statement string.
Results stream through `Statement::stream_arrow` and `Statement::step`, one engine chunk at a time, re-sliced to `QueryOptions::max_batch_rows`.
`discover` reads the engine catalog and reports each user table and view with its columns and DuckDB type text, and `cancel_handle` interrupts a running query through the crate's `interrupt_handle()`, which surfaces as `Error::Cancelled`; the capability report lists metadata discovery, query execution, result streaming and cancellation as supported, and writes as unsupported.
The module documentation of `crates/noetaxis-core/src/duckdb.rs` specifies the naming, the session shapes, discovery and cancellation.
No `duckdb` crate type appears outside the module.

### Source kind naming

The configuration kind is `SourceKind::File`, written `file`, and not `SourceKind::Duckdb`.
The kind says what the source is, one local data file, and the connector's `NAME`, `duckdb`, says which engine reads it.
A later router can then send a file source to another engine, or a SQLite file to DuckDB for cross-source work, without renaming a configuration kind once configurations use it.
[ADR 0008](0008-execution-routing.md) follows the same rule: its `SourceKind::DuckDb` says that the source is a DuckDB database file, not which engine reads a data file.

### Containment

Each connection is a private session: a new in-memory database for data files, or the DuckDB database file itself opened with `access_mode = READ_ONLY`.
`connect` opens it with the settings in the first eight rows below, the last two of which are the session's [resource limits](#resource-limits), then sets `allowed_paths` to exactly the canonical paths of the given files, creates one view per data file, sets `enable_external_access = false`, and finally sets `lock_configuration = true`.
The order is forced by DuckDB: `allowed_paths` can be set only after the database has started and only while external access is still on ([technology-evaluation.md](../architecture/technology-evaluation.md) section 2, "Verified in this repository").

Two layers refuse forbidden actions.
The gate is the read-only check in `execute`; the engine is the contained DuckDB session.
An action that fits in a SELECT passes the gate, so only the engine refuses it, and the tests attempt it in that form.
A statement-only action is refused by both, and each layer is proven on its own: the `duckdb::tests::engine_refuses_*` unit tests run the statement on the contained session directly with `execute_batch`, bypassing the gate, and assert DuckDB's own error; the `containment_*` tests in `tests/duckdb_containment.rs` go through `Connection::execute`.

Every setting, with its name and value exactly as in `src/duckdb.rs`:

| Setting | Value in code | What it refuses | Layer | Test that proves it |
| --- | --- | --- | --- | --- |
| `autoinstall_known_extensions` | `"false"` | Downloading a known extension when a query needs one | Engine | `no_extension_is_installed_or_loaded` asserts the value after CSV, Parquet and JSON queries |
| `autoload_known_extensions` | `"false"` | Loading a known extension from disk when a query needs one | Engine | `no_extension_is_installed_or_loaded` asserts the value after CSV, Parquet and JSON queries |
| `allow_community_extensions` | `"false"` | Installing or loading a community extension | Engine | `no_extension_is_installed_or_loaded` asserts the value; no test installs a community extension, because every `INSTALL` already fails on the extension directory (`engine_refuses_install`) |
| `allow_persistent_secrets` | `"false"` | Loading the file-backed secret storage | Engine | No test asserts its value or effect; `engine_refuses_set_and_reset` and `containment_settings_cannot_be_changed_from_sql` prove it cannot be changed from SQL |
| `extension_directory` | `"/dev/null"` | Writing or reading any extension file, and with external access off, `INSTALL` | Engine | `engine_refuses_install`, `no_extension_is_installed_or_loaded` |
| `temp_directory` | `""` | Creating a temporary directory, and adding one to the allowed directories when external access is turned off | Engine | No test asserts its value or effect; `engine_refuses_set_and_reset` and `containment_settings_cannot_be_changed_from_sql` prove it cannot be changed from SQL |
| `memory_limit` | `DuckDbLimits::memory_limit_bytes` as `"<n> bytes"`, 4 GiB by default | Holding more memory than the limit in one session, whatever the machine's memory | Engine | `engine_applies_the_limits_exactly`, `a_session_reports_the_configured_memory_limit_and_threads`, `a_session_without_limits_reports_the_defaults`, `sql_cannot_change_the_memory_limit_or_threads` |
| `threads` | `DuckDbLimits::threads`, 4 by default | Running a query on more threads than the limit, whatever the machine's core count | Engine | `engine_applies_the_limits_exactly`, `a_session_reports_the_configured_memory_limit_and_threads`, `a_session_without_limits_reports_the_defaults`, `sql_cannot_change_the_memory_limit_or_threads` |
| `allowed_paths` | `SET allowed_paths = [<file>, ...]`, the canonical paths of the given files as string literals | Every path but the given files, once external access is off; for a database file DuckDB adds the file's write-ahead log names itself, as the module documentation states | Engine | `containment_other_file_is_not_readable`, `containment_each_session_reads_no_other_file`; `engine_refuses_set_and_reset` and `containment_settings_cannot_be_changed_from_sql` assert the value of a one-file session, and `containment_each_session_allows_exactly_its_paths` that of a session over several files and over a database file |
| `enable_external_access` | `SET enable_external_access = false` | Reading another local file, `http`, `https` and `s3` paths, `COPY ... TO` and `EXPORT DATABASE`, `ATTACH` of a file, `INSTALL`, `LOAD` | Engine | `containment_other_file_is_not_readable`, `containment_http_and_s3_paths_are_refused`, `engine_refuses_copy_and_export`, `engine_refuses_attach`, `engine_refuses_install`, `engine_refuses_load` |
| `lock_configuration` | `SET lock_configuration = true` | `SET`, `SET GLOBAL`, `SET SESSION`, `RESET` and `RESET GLOBAL` of every setting above, `memory_limit` and `threads` included, and of `allowed_directories` | Engine | `engine_refuses_set_and_reset`; `containment_settings_cannot_be_changed_from_sql` then retries a forbidden read, which still fails; `sql_cannot_change_the_memory_limit_or_threads` also tries `PRAGMA memory_limit` and `PRAGMA threads` |

Every forbidden action, and the layers that refuse it:

| Action | Gate | Engine | Tests |
| --- | --- | --- | --- |
| Read another local file through `read_csv`, `read_parquet`, `read_text`, a quoted path in `FROM` or `glob` | Passes, it is a SELECT | Refuses, through `enable_external_access` with `allowed_paths` | `containment_other_file_is_not_readable` |
| Read an `http`, `https` or `s3` path | Passes, it is a SELECT | Refuses, through `enable_external_access` with `allowed_paths` | `containment_http_and_s3_paths_are_refused` |
| `COPY ... TO`, `EXPORT DATABASE` | Refuses | Refuses, through `enable_external_access` with `allowed_paths` | `containment_copy_and_export_write_no_file`, `engine_refuses_copy_and_export` |
| `ATTACH` of a file | Refuses | Refuses, through `enable_external_access` | `containment_attach_is_refused`, `engine_refuses_attach` |
| `ATTACH ':memory:'` | Refuses | Does not refuse; no file is touched | `containment_attach_is_refused`, `engine_refuses_attach` |
| `INSTALL`, `FORCE INSTALL` | Refuses | Refuses, through `enable_external_access` with `extension_directory` | `containment_install_is_refused`, `engine_refuses_install` |
| `LOAD` of an extension that is not compiled in, or of an extension file | Refuses | Refuses, through `enable_external_access` | `containment_load_is_refused`, `engine_refuses_load` |
| `SET` or `RESET` of a containment setting | Refuses | Refuses, through `lock_configuration` | `containment_settings_cannot_be_changed_from_sql`, `engine_refuses_set_and_reset` |
| `INSERT`, `UPDATE`, `DELETE`, `CREATE`, `DROP` of the view, `WITH ... DELETE`, several statements | Refuses with `Error::ReadOnly` | Not relied on | `writes_and_ddl_are_read_only_errors`, `non_select_and_multi_statement_sql_is_refused_before_it_runs` |

Both tables describe a session over one data file, as this ADR introduced it.
The refusal table in the module documentation of `crates/noetaxis-core/src/duckdb.rs` extends them to a session over several data files and to a session over a DuckDB database file, with the `containment_each_session_*` tests and the `engine_refuses_*_on_a_database` tests, including where the engine's answer differs for a database file.

### Extension policy

No extension is downloaded or loaded at run time.
CSV is read by DuckDB's core, and Parquet and JSON are statically linked through the crate features `parquet` and `json`.
The bundled build compiles with automatic install and load on by default, so the connector turns `autoinstall_known_extensions` and `autoload_known_extensions` off explicitly, sets the extension directory to `/dev/null`, and `enable_external_access = false` refuses `INSTALL` and `LOAD`.
`no_extension_is_installed_or_loaded` and the format tests prove the three formats work under that policy, and the offline check in Evidence runs the tests with the network denied and an empty home directory.

### Resource limits

The limits of a query come from `QueryOptions`, which every connector takes, and the limits of a session from `DuckDbLimits`, which only this connector has; the module documentation of `crates/noetaxis-core/src/duckdb.rs` specifies both under "Limits".

- `QueryOptions::max_rows`, when set, bounds the rows of the whole result.
  `execute` wraps the DuckDB stream in the core's `RowLimitStream`, which yields exactly that many rows and then a final `Error::RowLimit` when the result has more, and a result with at most that many rows ends cleanly.
  Cutting the result off drops the DuckDB stream and with it the pending result, which stops the query, also inside an engine chunk.
- `QueryOptions::statement_timeout`, when set, bounds how long a query may run.
  `execute` starts a timer thread before the read-only check and moves it into the stream; when the timeout expires, the timer interrupts the connection through the same `interrupt_handle()` as cancellation.
  An engine failure seen once the timer fired is `Error::Timeout` carrying the configured timeout, while a cancellation through `cancel_handle` stays `Error::Cancelled`.
  The time is wall-clock time from `execute` until the stream ends or is dropped, so it includes the time the consumer spends between chunks, and the timer is stopped and joined as soon as the stream ends, fails or is dropped, so it never interrupts a later query.
- `DuckDbLimits` holds the session's memory limit in bytes and its thread count, 4 GiB (`DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES`) and 4 threads (`DuckDbLimits::DEFAULT_THREADS`) by default, chosen through `DuckDbConnector::with_limits`.
  They are the `memory_limit` and `threads` rows of the settings table above: set when the session opens, before `allowed_paths`, and locked with the rest, so no SQL can change them.
  DuckDB's own defaults are 80% of the machine's memory and one thread per core; the explicit values bound one session whatever the machine.
  Because `temp_directory` is empty, nothing can spill to disk, so a query that needs more memory than the limit fails with DuckDB's out-of-memory error as `Error::Query`, which is why the default is generous.

The `noetaxis query` flags `--max-rows` and `--statement-timeout-ms` set the two query limits on every engine, and `--duckdb-memory-limit` and `--duckdb-threads` set `DuckDbLimits`; a row limit that is hit exits with status 3, and a statement timeout with status 4 ([ADR 0008](0008-execution-routing.md) describes how the CLI refuses the DuckDB flags for other engines).

### Build time

This is a build measurement, not a test result.
It was taken on 2026-12-15 on an Apple M5 with 10 cores and 32 GB of memory, macOS on arm64, with `rustc 1.94.1` and `cargo 1.94.1`, on a cold target directory, in the order of the CI job.
The machine was not idle: other processes kept the load average between about 11 and 38 during the runs, so the wall-clock figures are upper bounds for this machine.

Run 1, only the two DuckDB steps, with `CARGO_TARGET_DIR` set to a new empty directory:

| Step | Command | Wall clock | CPU time (user + system) |
| --- | --- | --- | --- |
| 1 | `cargo clippy -p noetaxis-core --no-default-features --features duckdb --all-targets -- -D warnings` | 2 min 13 s | 759 s |
| 2 | `cargo test -p noetaxis-core --no-default-features --features duckdb` | 2 min 25 s (build 2 min 8 s) | 855 s |

Run 2, every cargo step of the `rust` job in order, on another new empty target directory:

| Steps | Wall clock | CPU time (user + system) |
| --- | --- | --- |
| The five steps that existed before, from `cargo fmt --check` to `cargo test -p noetaxis-core --no-default-features` | 20 s | 53 s |
| `cargo clippy -p noetaxis-core --no-default-features --features duckdb --all-targets -- -D warnings` | 1 min 58 s | 786 s |
| `cargo test -p noetaxis-core --no-default-features --features duckdb` | 2 min 1 s (build 1 min 54 s) | 884 s |
| The whole job | 4 min 18 s | about 1,720 s |

In these runs the test step did not reuse the C++ build of the clippy step: it compiled `libduckdb-sys` again, and the target directory then held two `libduckdb-sys` build script binaries and two build script outputs.
This record first put that down to the `dev` and `test` profiles; that was wrong, as the next part shows.

How it carries over to CI, measured on GitHub on 2026-12-15, on the first run on pull request #31 (`ubuntu-latest`, cold, no cache):

- One cold compile of `libduckdb-sys` took 14 min 16 s: the workspace `cargo clippy --all-targets -- -D warnings` step ran from 14:42:41 to 14:56:57 UTC, almost all of it in that compile.
- `cargo test --workspace` then compiled `libduckdb-sys` again, from 14:57:25 to 15:11:24 UTC, and the job hit its 30-minute limit while the tests ran, before the four duckdb-only and postgres-only steps.
- The `parity` job's `cargo build -p noetaxis-cli` took 12 min 8 s.

Why the C++ was compiled again, found on a new empty target directory on the machine above on 2026-12-16 by comparing the fingerprints in `target/debug/.fingerprint`: the two `libduckdb-sys` build script units had the same features and profile, but different dependency units.
Down the graph, units such as `cfg-if`, `serde` and `sha2` differed in their profile, and `libc`'s build script in its features.
Without `--target`, cargo builds a host dependency (a dependency of a build script) as the same unit as the target dependency when they match, so what the target side of each command needs changes the host units under `libduckdb-sys`'s build script, and with them its unit and its `OUT_DIR`.
With an explicit target, host and target units are kept apart, and the build script unit no longer depends on the command:

| Command, in this order, with `--target aarch64-apple-darwin` on one new empty target directory | C++ compiled | Wall clock |
| --- | --- | --- |
| `cargo clippy --all-targets -- -D warnings` | yes | 119 s |
| `cargo test --workspace --no-run` | no, reused | 31 s |
| `cargo clippy -p noetaxis-core --no-default-features --features duckdb --all-targets -- -D warnings` | yes | 127 s |
| `cargo test -p noetaxis-core --no-default-features --features duckdb --no-run` | no, reused | 15 s |

Without `--target`, the same four commands on a new empty target directory compiled the C++ in each of them.
The duckdb-only commands still resolve another build script unit than the workspace ones even with a target, because their host dependencies differ.
So both Rust jobs set `CARGO_BUILD_TARGET`, and the two duckdb-only steps run in a job of their own, `rust-duckdb-only`, in parallel with the `rust` job: each job compiles DuckDB once, about 14 minutes on the runner, inside its 30-minute limit.
On the next run, at commit c07fd86 on 2026-12-15, every job passed: in the `rust` job the `Lint` step took 14 min 26 s and the `Test` step 2 min 56 s, reusing the C++ build, and the whole job 18 min 41 s; `rust-duckdb-only` took 13 min 32 s, with its test step 50 s; `parity` took 14 min 14 s.
No cache is added: a cache helps only warm runs, the cold run after a lockfile change still has to fit the timeout, and a cache action would be a new third-party dependency of the workflow.

Note of 2026-12-16, for the last milestone of Phase 3: the `parity` job gained a step, "Run the end-to-end acceptance test", which runs `node --import tsx --test test/parity/acceptance.test.ts` after the `.datactx` import check.
Like the two steps before it, it only runs `node` on the binary that the job's one `cargo build -p noetaxis-cli` step produced, and adds no cargo invocation, so the job still compiles DuckDB once; no other job changed.
Its wall clock was about 51 s (50.6 s as `node --test` reports it), measured locally on the Apple M5 with 10 cores above, against a debug build; it is a local measurement, not a CI one, and the workflow has not been run with this step.
No timeout changed: every job keeps its limit, and the `parity` job its 30 minutes, against the 14 min 14 s it took on the run above, before this step and the `.datactx` import check were added.

Note of 2026-12-17, after Phase 3 was merged: on the last run of pull request #32, at commit 2786a4e, the `rust` job took 29 min 10 s against its 30-minute limit.
Its `Lint` step took 15 min 10 s and its `Test` step 11 min 57 s, of which the test binaries ran for about 463 s; six CLI test files that run discovery and the engine evaluation on the evaluation datasets took 38 s to 87 s each (`metric.rs`, `resolve.rs`, `graph_import.rs`, `model.rs`, `graph_discovery.rs` and `eval.rs`).
The cause is the debug profile: `libduckdb-sys` compiles the bundled C++ with the profile's optimization level and debug setting, so DuckDB ran unoptimized and every query of those tests was slow.
The workspace manifest now sets `opt-level = 1` and `debug = false` for the package `libduckdb-sys` in the `dev` profile, which the `test` profile inherits; release builds and every other package are unchanged.
Measured on the Apple M5 above on 2026-12-17, each row on a new empty target directory with `--target aarch64-apple-darwin`, in the same session:

| `libduckdb-sys` in `dev` | `cargo clippy --all-targets -- -D warnings` | `cargo test --workspace --no-run` after it | Five slowest CLI test files | Target directory |
| --- | --- | --- | --- | --- |
| unchanged (no optimization, debug information) | 207 s | 70 s | 129 s | 14 GB |
| `opt-level = 2`, `debug = false` | 208 s | 47 s | 17 s | 4.5 GB |
| `opt-level = 1`, `debug = false` | 182 s | 37 s | 19 s | not measured |

The five test files are `metric.rs`, `resolve.rs`, `model.rs`, `graph_import.rs` and `eval.rs` of `noetaxis-cli`, run together with `cargo test -p noetaxis-cli --test ...`.
Level 1 is chosen: its compile is the shortest of the three and its tests are as fast as at level 2 within the noise of a loaded machine.
With it, locally, the workspace tests outside PostgreSQL, the duckdb-only lint and tests, the parity check, the `.datactx` import check, the acceptance test and both engine evaluations (18/18 and 25/25) passed.
The PostgreSQL tests could not run locally that day, because the Docker disk the fixture writes to was full; the CI run of pull request #33, which made this change, ran them.
On that run, at commit f56b433, every job passed, and the `rust` job took 16 min 34 s instead of 29 min 10 s: its `Lint` step took 11 min 43 s and its `Test` step 2 min 58 s.
The `rust-duckdb-only` job took 10 min 26 s and the `parity` job 10 min 33 s, of which 9 min 16 s was the build of the CLI.
The cost is that a debugger stepping into DuckDB's C++ in a debug build sees optimized code without its debug information; to get it back, remove the two settings locally.

## Trade-offs

Compiling DuckDB from source makes the first build with the feature take minutes instead of seconds, locally and in CI, about 14 minutes per cold compile on the GitHub runner, and CI compiles it in three parallel jobs (`rust`, `rust-duckdb-only` and `parity`).
In exchange the build needs no network, the binary links DuckDB statically, and the engine is exactly the v2.0.1 that the tilde pin selects.
The feature is off by default, so the default core build does not pay that cost; the CLI does since [ADR 0008](0008-execution-routing.md), because it enables the feature.
Containment rests on DuckDB's own settings, so it is only as strong as DuckDB's enforcement of them; the tests attempt each forbidden action against the real engine, but they cannot prove the absence of a route they do not try.
The gate uses DuckDB's parser instead of a hand-written one, so it agrees with the engine on what a statement is, at the cost of one extra query per `execute`.
No temporary directory keeps the session from writing anything outside its given files, at the cost of spilling: a query that does not fit in the memory limit fails instead of slowing down.
A statement timeout costs one timer thread per query that has one.

## Limitations

- A data file is reached only under its file stem: a stem that is not a plain identifier, and two stems that are equal compared ASCII case-insensitively, are refused rather than renamed.
- A DuckDB database file is queried alone, never together with data files or another database ([ADR 0008](0008-execution-routing.md)).
- `extension_directory` is `/dev/null`, which is a Unix path; Windows is not covered.
- `allow_persistent_secrets` and `temp_directory` are set and locked, but no test asserts their value or their effect.
- `ATTACH ':memory:'` is refused only by the gate in a session over data files.
- Engine refusals inside a SELECT surface as `Error::Query` with DuckDB's message; the connector does not reclassify them.
- The build time is a local measurement carried over to CI by estimate; the workflow has not been run with these steps.
- Discovery reports no constraints, and a column of a view over a data file always accepts NULL.
- Nothing spills to disk: a query that needs more than the memory limit fails with DuckDB's out-of-memory error; `engine_applies_the_limits_exactly` shows that error only on the raw session with a limit of 1000 bytes, and no test shows it through `execute` or under the default limit.
- The statement timeout is wall-clock time that includes the consumer's time between chunks, and the rows of a chunk already fetched when the timer fires are still yielded, so with a `max_batch_rows` below the chunk size a few batches can arrive after the timeout.
- The CLI surface and the execution router are [ADR 0008](0008-execution-routing.md).

## Reversibility

The feature is off by default and no `duckdb` crate type leaves the module, so removing the connector is deleting the module, its tests and fixtures, the feature, the pin, the two CI steps, and the `duckdb` feature and the DuckDB arm of the routed commands in `noetaxis-cli`.
Switching to a prebuilt library is a change of the features in the root pin, but it brings back the network at build time and a shared library to ship.
Moving to another `duckdb` release is a change of the tilde pin, after which the containment tests have to pass again, because setting names and their rules are engine behavior.
`SourceKind::File` is public API of the core; renaming it later is a breaking change, cheap now because only tests construct it.

## Evidence

- Tests, all in `cargo test -p noetaxis-core --no-default-features --features duckdb` and listed by its `-- --list`: the unit tests `duckdb::tests::engine_refuses_copy_and_export`, `duckdb::tests::engine_refuses_attach`, `duckdb::tests::engine_refuses_install`, `duckdb::tests::engine_refuses_load` and `duckdb::tests::engine_refuses_set_and_reset`; in `tests/duckdb_containment.rs`, `containment_copy_and_export_write_no_file`, `containment_other_file_is_not_readable`, `containment_attach_is_refused`, `containment_install_is_refused`, `containment_load_is_refused`, `containment_http_and_s3_paths_are_refused`, `containment_settings_cannot_be_changed_from_sql`, `writes_and_ddl_are_read_only_errors`, `a_semicolon_inside_a_literal_identifier_or_comment_is_one_statement` and `no_extension_is_installed_or_loaded`; in `tests/duckdb.rs`, among others, `csv_users_reads_names_types_and_values`, `parquet_orders_reads_names_types_and_values`, `json_products_reads_names_types_and_values`, `every_format_yields_batches_within_the_bound`, `results_beyond_the_vector_size_are_bounded_and_ordered`, `non_select_and_multi_statement_sql_is_refused_before_it_runs`, `invalid_targets_are_config_errors`, `a_missing_or_unreadable_file_is_a_connection_error_naming_the_path` and `capabilities_match_behavior`.
- Offline check, on macOS: `HOME=<scratch>/emptyhome sandbox-exec -p '(version 1)(allow default)(deny network*)' cargo test --offline -p noetaxis-core --no-default-features --features duckdb`, with `CARGO_HOME` and `RUSTUP_HOME` pointing at the real ones; it passes when every test passes and `<scratch>/emptyhome` then holds no `.duckdb` directory.
- Resource limits, in the same test run: the unit test `duckdb::tests::engine_applies_the_limits_exactly`; in `tests/duckdb_limits.rs`, `a_cut_off_result_yields_exactly_max_rows_then_the_row_limit`, `the_row_limit_cuts_inside_an_engine_chunk`, `a_result_within_the_row_limit_ends_cleanly`, `a_statement_past_its_timeout_fails_with_the_timeout`, `the_timeout_counts_the_time_between_chunks`, `a_timeout_does_not_leak_into_later_queries`, `a_cancel_under_a_long_timeout_is_still_a_cancellation`, `a_session_reports_the_configured_memory_limit_and_threads`, `a_session_without_limits_reports_the_defaults` and `sql_cannot_change_the_memory_limit_or_threads`.
- The limits through the CLI, in `cargo test -p noetaxis-cli` and `crates/noetaxis-cli/tests/limits.rs`: `max_rows_cuts_a_csv_file_off_with_a_notice_and_status_3`, `max_rows_cuts_a_duckdb_database_off_with_a_notice_and_status_3`, `statement_timeout_stops_a_long_duckdb_query_over_a_csv_file_with_status_4`, `statement_timeout_stops_a_long_query_on_a_duckdb_database_with_status_4`, `duckdb_limit_flags_are_the_settings_the_session_reports` and `invalid_limit_values_are_usage_errors_before_any_source_is_opened`; `target/debug/noetaxis query --help` lists the five limit flags and exit statuses 0 to 4.
- Build measurement: the commands and figures in "Build time" above.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 2: the build modes, the tilde pin, and the facts verified in this repository (bundled v2.0.1, the extensions the `cc` build links, the automatic install and load defaults, the setting names, the `allowed_paths` rule, `prepare` running leading statements, and `step` after `stream_arrow`), each with its command, crate source path or test.
- [ADR 0004](0004-connector-strategy-adbc-deferred.md): the connector traits, and the packaging cost of drivers that are shared libraries.
- [ROADMAP.md](../../ROADMAP.md) "Principles": use DuckDB, but not as a gateway.
- Several files, database files, discovery and cancellation, in the same test run: in `tests/duckdb.rs`, `several_files_are_queried_together`, `colliding_file_names_are_config_errors`, `an_invalid_file_name_is_a_config_error`, `database_file_answers_tables_and_views`, `database_file_stays_byte_identical_without_sidecars`, `database_file_with_a_misleading_extension_opens`, `discover_lists_file_relations_with_duckdb_types`, `discover_lists_database_tables_and_views` and `cancel_interrupts_a_long_query`; `capabilities_match_behavior` checks each stated capability against the matching method.

## Amendment (2026-12-15)

[ADR 0008](0008-execution-routing.md) extended this connector, and the text above was corrected in place where it had become false.
What changed: a session reads one or more data files together or one DuckDB database file opened read-only, instead of exactly one data file; `discover` and `cancel_handle` are implemented and reported as supported instead of returning `Error::Unsupported`; `allowed_paths` lists every given file instead of one; `noetaxis-cli` enables the `duckdb` feature; and the title, which said "for one local data file", now says "for local files".
The build mode, the pin, the settings, their order, the read-only check and the one-file containment tests are unchanged.

Query and session limits were added after that, and the text above was corrected in place again where it said that later work decides resource limits.
What changed: the connector applies `QueryOptions::max_rows` and `QueryOptions::statement_timeout`, and the session opens with the two further settings `memory_limit` and `threads` from `DuckDbLimits`, set before `allowed_paths` and locked with the rest, as [Resource limits](#resource-limits) describes.
