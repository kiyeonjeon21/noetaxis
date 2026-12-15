# ADR 0007: Embedded DuckDB for one local data file

Status: Accepted (2026-12-15)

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

The root manifest pins `duckdb = { version = "~1.20001", default-features = false, features = ["parquet", "json"] }`, and `noetaxis-core` depends on it only through its `duckdb` feature, which is off by default; `noetaxis-cli` does not enable it.
In `libduckdb-sys` 1.20001.0 the `parquet` and `json` features each imply `bundled`, so DuckDB v2.0.1 is compiled from the C++ sources inside the crate with the `cc` crate, and the Parquet and JSON readers are linked into the library.
`default-features = false` drops `download-lib`, so nothing is downloaded at build time.

The connector is the module `noetaxis_core::duckdb` (`src/duckdb.rs`, `src/duckdb/stream.rs`), whose module documentation is the specification.
It reads exactly one `.csv`, `.parquet` or `.json` file, chosen by extension, through an explicitly named reader function, and exposes it as one view named after the file stem.
`execute` refuses anything but a single SELECT with `Error::ReadOnly` before `prepare` is called, using DuckDB's own parser through `json_serialize_sql`, because `prepare` in `duckdb` 1.20001.0 runs every statement but the last of a multi-statement string.
Results stream through `Statement::stream_arrow` and `Statement::step`, one engine chunk at a time, re-sliced to `QueryOptions::max_batch_rows`.
`discover` and `cancel_handle` return `Error::Unsupported`, and the capability report says so.
No `duckdb` crate type appears outside the module.

### Source kind naming

The configuration kind is `SourceKind::File`, written `file`, and not `SourceKind::Duckdb`.
The kind says what the source is, one local data file, and the connector's `NAME`, `duckdb`, says which engine reads it.
A later router can then send a file source to another engine, or a SQLite file to DuckDB for cross-source work, without renaming a configuration kind once configurations use it.

### Containment

Each connection is a private in-memory database.
`connect` opens it with the settings in the first six rows below, then sets `allowed_paths` to the one file, creates the view, sets `enable_external_access = false`, and finally sets `lock_configuration = true`.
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
| `allowed_paths` | `SET allowed_paths = [<file>]`, the canonical path as a string literal | Every path but the one file, once external access is off | Engine | `containment_other_file_is_not_readable`; `engine_refuses_set_and_reset` and `containment_settings_cannot_be_changed_from_sql` assert the value is exactly the one file |
| `enable_external_access` | `SET enable_external_access = false` | Reading another local file, `http`, `https` and `s3` paths, `COPY ... TO` and `EXPORT DATABASE`, `ATTACH` of a file, `INSTALL`, `LOAD` | Engine | `containment_other_file_is_not_readable`, `containment_http_and_s3_paths_are_refused`, `engine_refuses_copy_and_export`, `engine_refuses_attach`, `engine_refuses_install`, `engine_refuses_load` |
| `lock_configuration` | `SET lock_configuration = true` | `SET`, `SET GLOBAL`, `SET SESSION`, `RESET` and `RESET GLOBAL` of every setting above, and of `allowed_directories` | Engine | `engine_refuses_set_and_reset`; `containment_settings_cannot_be_changed_from_sql` then retries a forbidden read, which still fails |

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

### Extension policy

No extension is downloaded or loaded at run time.
CSV is read by DuckDB's core, and Parquet and JSON are statically linked through the crate features `parquet` and `json`.
The bundled build compiles with automatic install and load on by default, so the connector turns `autoinstall_known_extensions` and `autoload_known_extensions` off explicitly, sets the extension directory to `/dev/null`, and `enable_external_access = false` refuses `INSTALL` and `LOAD`.
`no_extension_is_installed_or_loaded` and the format tests prove the three formats work under that policy, and the offline check in Evidence runs the tests with the network denied and an empty home directory.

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

The test step does not reuse the C++ build of the clippy step.
In both runs it compiled `libduckdb-sys` again, and the target directory then held two `libduckdb-sys` build script binaries and two build script outputs.
`cargo test` builds under the `test` profile and `cargo clippy` under `dev`: `cargo check -v -p noetaxis-core --no-default-features --features duckdb --all-targets` on the same target directory right after run 1 reported `Fresh libduckdb-sys`, so the `dev` profile output is reused and the `test` profile one is separate.
Running the test step first would not help, because the clippy step would then compile it again.

How it carries over to CI: the measurement is local, and the CI runner was not measured.
The C++ compile is parallel (`libduckdb-sys` builds it with the `cc` crate's `parallel` feature), so the job's CPU time is the better basis than this machine's wall clock.
On the standard `ubuntu-latest` runner of a public repository, assumed here to have 4 vCPUs, about 1,720 CPU seconds take at least 7 minutes with perfect parallelism and per-core speed equal to this machine's, and about 14 minutes if a runner vCPU is half as fast.
With checkout and the toolchain install, a cold job is therefore expected to take roughly 8 to 16 minutes.
The previous `timeout-minutes: 15` left no margin for that, so the `rust` job's timeout is raised to 30, with the reason in a comment in `.github/workflows/ci.yml`.
No cache is added: a cache helps only warm runs, the cold run after a lockfile change still has to fit the timeout, and a cache action would be a new third-party dependency of the workflow.
The first CI run with these steps will give the real figure; if it is far from the estimate, the timeout should be revisited.

## Trade-offs

Compiling DuckDB from source makes the first build with the feature take minutes instead of seconds, locally and in CI, and the C++ is compiled twice in the CI job because `cargo clippy` and `cargo test` build under different profiles.
In exchange the build needs no network, the binary links DuckDB statically, and the engine is exactly the v2.0.1 that the tilde pin selects.
The feature is off by default, so neither the default core build nor the CLI pays that cost.
Containment rests on DuckDB's own settings, so it is only as strong as DuckDB's enforcement of them; the tests attempt each forbidden action against the real engine, but they cannot prove the absence of a route they do not try.
The gate uses DuckDB's parser instead of a hand-written one, so it agrees with the engine on what a statement is, at the cost of one extra query per `execute`.

## Limitations

- One file per session, and one view named after it; several files in one session, name collisions and DuckDB database files are later work.
- `extension_directory` is `/dev/null`, which is a Unix path; Windows is not covered.
- `allow_persistent_secrets` and `temp_directory` are set and locked, but no test asserts their value or their effect.
- `ATTACH ':memory:'` is refused only by the gate.
- Engine refusals inside a SELECT surface as `Error::Query` with DuckDB's message; the connector does not reclassify them.
- The build time is a local measurement carried over to CI by estimate; the workflow has not been run with these steps.
- Later milestones decide: discovery of tables and columns with DuckDB types, cancellation through `interrupt_handle()`, resource limits (rows, statement time, memory, threads), the CLI surface, and the execution router.

## Reversibility

The feature is off by default and no `duckdb` crate type leaves the module, so removing the connector is deleting the module, its tests and fixtures, the feature, the pin and the two CI steps.
Switching to a prebuilt library is a change of the features in the root pin, but it brings back the network at build time and a shared library to ship.
Moving to another `duckdb` release is a change of the tilde pin, after which the containment tests have to pass again, because setting names and their rules are engine behavior.
`SourceKind::File` is public API of the core; renaming it later is a breaking change, cheap now because only tests construct it.

## Evidence

- Tests, all in `cargo test -p noetaxis-core --no-default-features --features duckdb` and listed by its `-- --list`: the unit tests `duckdb::tests::engine_refuses_copy_and_export`, `duckdb::tests::engine_refuses_attach`, `duckdb::tests::engine_refuses_install`, `duckdb::tests::engine_refuses_load` and `duckdb::tests::engine_refuses_set_and_reset`; in `tests/duckdb_containment.rs`, `containment_copy_and_export_write_no_file`, `containment_other_file_is_not_readable`, `containment_attach_is_refused`, `containment_install_is_refused`, `containment_load_is_refused`, `containment_http_and_s3_paths_are_refused`, `containment_settings_cannot_be_changed_from_sql`, `writes_and_ddl_are_read_only_errors`, `a_semicolon_inside_a_literal_identifier_or_comment_is_one_statement` and `no_extension_is_installed_or_loaded`; in `tests/duckdb.rs`, among others, `csv_users_reads_names_types_and_values`, `parquet_orders_reads_names_types_and_values`, `json_products_reads_names_types_and_values`, `every_format_yields_batches_within_the_bound`, `results_beyond_the_vector_size_are_bounded_and_ordered`, `non_select_and_multi_statement_sql_is_refused_before_it_runs`, `invalid_targets_are_config_errors`, `a_missing_or_unreadable_file_is_a_connection_error_naming_the_path` and `capabilities_match_behavior`.
- Offline check, on macOS: `HOME=<scratch>/emptyhome sandbox-exec -p '(version 1)(allow default)(deny network*)' cargo test --offline -p noetaxis-core --no-default-features --features duckdb`, with `CARGO_HOME` and `RUSTUP_HOME` pointing at the real ones; it passes when every test passes and `<scratch>/emptyhome` then holds no `.duckdb` directory.
- Build measurement: the commands and figures in "Build time" above.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 2: the build modes, the tilde pin, and the facts verified in this repository (bundled v2.0.1, the extensions the `cc` build links, the automatic install and load defaults, the setting names, the `allowed_paths` rule, `prepare` running leading statements, and `step` after `stream_arrow`), each with its command, crate source path or test.
- [ADR 0004](0004-connector-strategy-adbc-deferred.md): the connector traits, and the packaging cost of drivers that are shared libraries.
- [ROADMAP.md](../../ROADMAP.md) "Principles": use DuckDB, but not as a gateway.
