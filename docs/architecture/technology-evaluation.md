# Technology evaluation for the Noetaxis Rust core

Status: research input for ADRs.
All facts below were checked on 2026-12-15, except those of section 12, which were checked from 2026-12-17, those of sections 13 and 14, which were checked on 2026-12-18, and those of section 15, which were checked on 2026-12-19.
Each section ends with a numbered source list, and every source entry carries its check date.
Claims reference those sources as `[n]`.
Where a fact could not be confirmed from a primary source, the text says "not verified".

Version, license and MSRV values for crates come from the crates.io API record of the newest stable release (`max_stable_version`, `license`, `rust_version`).
"MSRV" means the `rust-version` field the crate publishes; "none published" means the field is empty.

Local toolchain on the development machine at the time of writing: `rustc 1.94.1` (output of `rustc --version`, 2026-12-15).
This matters for crates whose MSRV is above 1.94 (see DataFusion).

## 1. arrow-rs (`arrow`, `arrow-array`, `arrow-ipc`, `arrow-schema`)

| Crate | Latest | Released | License | MSRV |
| --- | --- | --- | --- | --- |
| `arrow` | 60.2.0 | 2026-11-21 | Apache-2.0 | 1.88 |
| `arrow-array` | 60.2.0 | 2026-11-21 | Apache-2.0 AND MIT | 1.88 |
| `arrow-ipc` | 60.2.0 | 2026-11-21 | Apache-2.0 | 1.88 |
| `arrow-schema` | 60.2.0 | 2026-11-21 | Apache-2.0 | 1.88 |

Sources: [1], [2], [3], [4].

Release cadence:

- The project states it "releases approximately monthly", follows Semantic Versioning, and releases new major versions "at most once a quarter" [5].
- Observed major releases: 57.0.0 (2025-10-23), 58.0.0 (2026-02-23), 59.0.0 (2026-06-09), 60.0.0 (2026-09-15 on crates.io) [1].
  That is four majors in roughly eleven months.
- Older majors receive maintenance patches: 57.3.3, 58.4.2 and 59.3.3 were all published 2026-11-17, from `57_maintenance` / `59_maintenance` style branches [1], [6].
- MSRV "can only be updated in major releases", and minor releases keep the same MSRV [5].
- Deprecated APIs generally stay for at least two major releases before removal [5].

How breaking a major is:

- 60.0.0 lists 24 entries under "Breaking changes" [6].
  Most are Parquet or Flight, but several touch the in-memory API that a connector layer would use: schema and field metadata moved from `HashMap<String, String>` to a `Metadata` struct, FFI struct fields were made private, `FFI_ArrowSchema::with_metadata` became `unsafe`, and the MSRV moved to 1.88 [6].
- 59.0.0 lists 10 breaking entries and 58.0.0 lists 7 [6].
- Conclusion: every major is a real API break for some users, and the metadata change in 60 shows that even `arrow-schema` users are exposed.

Crate layout relevant to a narrow dependency:

- `arrow` 60.2.0 is a facade over `arrow-arith`, `arrow-array`, `arrow-buffer`, `arrow-cast`, `arrow-data`, `arrow-ord`, `arrow-row`, `arrow-schema`, `arrow-select`, `arrow-string`, with `arrow-ipc`, `arrow-csv`, `arrow-json` optional [7].
- The Arrow C Data and C Stream interfaces are available directly in `arrow-array` behind its `ffi` feature (`arrow_array::ffi`, `arrow_array::ffi_stream`), and `RecordBatchReader` is defined in `arrow-array` [8], [9].
- The C Data Interface is specified as ABI-stable: "Once this specification is supported in an official Arrow release, the C ABI is frozen", and it is designed for integration "without an explicit dependency (either at compile-time or runtime) on the Arrow software project" [10].
  This is what makes it usable as a bridge between two different arrow-rs majors in one process.

Platform support: arrow-rs is pure Rust; macOS and Linux are normal targets.
iOS: not verified (no statement found in the README) [5].

Maintenance: repository pushed 2026-12-14, not archived [11].

Sources:

1. https://crates.io/api/v1/crates/arrow (checked 2026-12-15)
2. https://crates.io/api/v1/crates/arrow-array (checked 2026-12-15)
3. https://crates.io/api/v1/crates/arrow-ipc (checked 2026-12-15)
4. https://crates.io/api/v1/crates/arrow-schema (checked 2026-12-15)
5. https://github.com/apache/arrow-rs/blob/main/README.md (checked 2026-12-15)
6. https://api.github.com/repos/apache/arrow-rs/releases (release notes for 60.0.0, 59.0.0, 58.0.0, 57.3.3, 59.3.3; checked 2026-12-15)
7. https://crates.io/api/v1/crates/arrow/60.2.0/dependencies (checked 2026-12-15)
8. https://crates.io/api/v1/crates/arrow-array/60.2.0 (feature list; checked 2026-12-15)
9. https://docs.rs/arrow-array/60.2.0/arrow_array/ffi_stream/index.html (checked 2026-12-15)
10. https://arrow.apache.org/docs/format/CDataInterface.html (checked 2026-12-15)
11. https://api.github.com/repos/apache/arrow-rs (checked 2026-12-15)

## 2. duckdb-rs (`duckdb`)

| Field | Value |
| --- | --- |
| Latest | 1.20001.0, released 2026-11-20 [1] |
| Embedded DuckDB | v2.0.1 (DuckDB v2.0.1 released 2026-11-20) [2], [3] |
| License | MIT [1] |
| MSRV | 1.88 [1]; rolling, "may only be updated when the encoded DuckDB major/minor version changes" [4] |
| Arrow | `arrow` `^60`, `default-features = false`, features `ffi` and `prettyprint`, non-optional [5] |

Versioning: "Starting with DuckDB `v1.5.0`, the duckdb-rs version encodes the DuckDB version in its second semver component", format `1.MAJOR_MINOR_PATCH.x` [4].
The README recommends a tilde requirement (`~1.20001.0`) "to receive duckdb-rs patch releases without automatically moving to a different bundled DuckDB version" [4].

Build modes [4]:

- `bundled`: compiles DuckDB from C++ source with the `cc` crate.
  The compressed `libduckdb-sys` 1.20001.0 crate is about 9.2 MB [6].
  Wall-clock build cost, measured on 2026-12-15 for `default-features = false` with the `parquet` and `json` features on an Apple M5 (10 cores, 32 GB, macOS arm64, `rustc 1.94.1`), on a cold target directory and with other load on the machine: `cargo clippy -p noetaxis-core --no-default-features --features duckdb --all-targets -- -D warnings` took 1 min 58 s to 2 min 13 s (about 760 to 790 CPU seconds), and the `cargo test -p noetaxis-core --no-default-features --features duckdb` that followed took 2 min 1 s to 2 min 25 s (about 855 to 885 CPU seconds), because the `test` profile compiles the C++ again.
  The README does not quantify it; the full measurement and how it carries over to CI are in [ADR 0007](../decisions/0007-embedded-duckdb.md) "Build time".
- Default (no `bundled`): the build script downloads a pinned prebuilt DuckDB shared library (`download-lib` feature, on by default, which pulls `ureq`/`rustls` into the build script) and links dynamically [4], [6].
  The pin file currently points at `https://install.duckdb.org/v2.0.1` [7].
- `DUCKDB_LIB_DIR`: link a system library.
- "Cross-compiling with `bundled` is best-effort (not covered by CI)" [4].
- `libduckdb-sys` declares `links = "duckdb"`, so only one copy can exist in a dependency graph [8].

Arrow interop API (on `Statement`) [9]:

- `query_arrow(params) -> Result<Arrow<'_>>`: "returning a handle to the resulting vector of arrow RecordBatch".
- `stream_arrow(params) -> Result<ArrowStream<'_>>`: same, "in streaming way"; it takes no schema argument in this version.
- `step() -> Result<Option<StructArray>>`.
- The 1.20000.x release notes state that `stream_arrow` "now yields `Result<RecordBatch>` and returns fetch errors (interrupts, cast errors, I/O) instead of panicking" (PR #664) [10].
  Older examples that pass a schema to `stream_arrow` do not match the current signature.
- Arrow into DuckDB: `vtab-arrow` (query an in-memory RecordBatch) and `appender-arrow` (bulk insert) features [4].

Cancellation: `Connection::interrupt_handle()` returns `Arc<InterruptHandle>`, documented as "Get a handle to interrupt long-running queries"; the handle's `interrupt()` is called from another thread [11].

Thread safety: `Connection` is `Send` and `!Sync` [11].
`try_clone()` "Creates a new connection to the already-opened database" [11], which is the route to one connection per worker.

Platforms: README covers Linux (glibc and musl prebuilt archives), macOS and Windows [4].
iOS: not verified (not mentioned in the README) [4].

Maintenance: very active; releases roughly monthly through 2026 [1], repository pushed 2026-12-14 [12].
A separate beta crate `duckdb-neo` 0.20001.0 ("Ergonomic wrapper for DuckDB's v2 C API (beta)") exists [13]; its future relationship to `duckdb` is not verified.

### Verified in this repository (2026-12-15)

These facts were checked against `duckdb` 1.20001.0 and `libduckdb-sys` 1.20001.0 as built by the core's `duckdb` feature (`default-features = false`, features `parquet` and `json`), with the evidence named on each line.
Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`.
Test names are tests of `noetaxis-core`, run with `cargo test -p noetaxis-core --no-default-features --features duckdb`.

- The bundled engine is DuckDB v2.0.1: `tar -xzOf libduckdb-sys-1.20001.0/duckdb.tar.gz duckdb/src/function/table/version/pragma_version.cpp | grep 'define DUCKDB_VERSION'` prints `#define DUCKDB_VERSION "v2.0.1"`.
- The features `parquet` and `json` each imply `bundled` (`libduckdb-sys-1.20001.0/Cargo.toml`, `json = ["bundled"]` and `parquet = ["bundled"]`), and with `default-features = false` the build has no download path: `cargo tree -p noetaxis-core --no-default-features --features duckdb -e all | grep -cE 'ureq|rustls'` prints `0`.
- The `cc` build links only the `core_functions` extension, plus `parquet`, `json` and `icu` when their features are on (`libduckdb-sys-1.20001.0/build_bundled_cc.rs`, `extension_enabled`, lines 37 to 44).
- That build compiles with automatic extension install and load on by default (`libduckdb-sys-1.20001.0/build_bundled_cc.rs` lines 80 and 81 define `DUCKDB_EXTENSION_AUTOINSTALL_DEFAULT` and `DUCKDB_EXTENSION_AUTOLOAD_DEFAULT` as `1`), so a contained session has to turn both off itself.
- These setting names exist in the bundled v2.0.1 source: `autoinstall_known_extensions`, `autoload_known_extensions`, `allow_community_extensions`, `allow_persistent_secrets`, `extension_directory`, `temp_directory`, `allowed_paths`, `enable_external_access` and `lock_configuration`.
  `tar -xzOf libduckdb-sys-1.20001.0/duckdb.tar.gz duckdb/src/include/duckdb/main/settings.hpp | grep -cE 'Name = "(autoinstall_known_extensions|autoload_known_extensions|allow_community_extensions|allow_persistent_secrets|extension_directory|temp_directory|allowed_paths|enable_external_access|lock_configuration)"'` prints `9`.
- `allowed_paths` can be set only after the database has started and only while `enable_external_access` is still on (`duckdb/src/main/settings/custom_settings.cpp` in `libduckdb-sys-1.20001.0/duckdb.tar.gz`, `AllowedPathsSetting::SetGlobal`, lines 363 to 378).
- CSV, Parquet and JSON files are read with no extension installed or loaded at run time, with `autoinstall_known_extensions` and `autoload_known_extensions` off and the extension directory set to `/dev/null`: `csv_users_reads_names_types_and_values`, `parquet_orders_reads_names_types_and_values`, `json_products_reads_names_types_and_values` and `no_extension_is_installed_or_loaded`.
- `Connection::prepare` runs every statement of a multi-statement string except the last, and prepares only the last (`duckdb-1.20001.0/src/inner_connection.rs`, `InnerConnection::prepare`, lines 142 to 161, "Execute all intermediate statements").
  A read-only check therefore has to judge the whole string before `prepare` is called.
- `Statement::step` fetches the chunks of the result that `Statement::stream_arrow` started: `stream_arrow` calls `execute_streaming` (`duckdb-1.20001.0/src/statement.rs` line 156, `duckdb-1.20001.0/src/raw_statement.rs` line 172), and the public `step` (`statement.rs` line 417) reads the next chunk of that executed result (`raw_statement.rs` line 83).
  The connector's stream is built on exactly that pair, and `every_format_yields_batches_within_the_bound` and `results_beyond_the_vector_size_are_bounded_and_ordered` pass through it.

Sources:

1. https://crates.io/api/v1/crates/duckdb (checked 2026-12-15)
2. https://api.github.com/repos/duckdb/duckdb/releases (checked 2026-12-15)
3. https://github.com/duckdb/duckdb-rs/blob/main/crates/libduckdb-sys/.duckdb-release (checked 2026-12-15)
4. https://github.com/duckdb/duckdb-rs/blob/main/README.md (checked 2026-12-15)
5. https://crates.io/api/v1/crates/duckdb/1.20001.0/dependencies (checked 2026-12-15)
6. https://crates.io/api/v1/crates/libduckdb-sys/1.20001.0 (checked 2026-12-15)
7. https://raw.githubusercontent.com/duckdb/duckdb-rs/main/crates/libduckdb-sys/.duckdb-release (checked 2026-12-15)
8. https://github.com/duckdb/duckdb-rs/blob/main/crates/libduckdb-sys/Cargo.toml (checked 2026-12-15)
9. https://docs.rs/duckdb/1.20001.0/duckdb/struct.Statement.html (checked 2026-12-15)
10. https://github.com/duckdb/duckdb-rs/releases (v1.20000.1 and v1.20000.2 notes; checked 2026-12-15)
11. https://docs.rs/duckdb/1.20001.0/duckdb/struct.Connection.html (checked 2026-12-15)
12. https://api.github.com/repos/duckdb/duckdb-rs (checked 2026-12-15)
13. https://crates.io/api/v1/crates/duckdb-neo (checked 2026-12-15)

## 3. Apache ADBC for Rust

### Rust crates from `apache/arrow-adbc`

| Crate | Latest | Released | License | MSRV | Arrow requirement |
| --- | --- | --- | --- | --- | --- |
| `adbc_core` | 0.25.0 | 2026-10-26 | Apache-2.0 | 1.85 | `arrow-array`, `arrow-schema` `>=58, <61` |
| `adbc_driver_manager` | 0.25.0 | 2026-10-26 | Apache-2.0 | 1.85 | `>=58, <61` |
| `adbc_ffi` | 0.25.0 | 2026-10-26 | Apache-2.0 | 1.85 | `>=58, <61` |
| `adbc_datafusion` | 0.23.0 | 2026-04-07 | Apache-2.0 | 1.88.0 | `^58.1.0`, `datafusion ^53` |
| `adbc_snowflake` | 0.23.0 | 2026-04-07 | Apache-2.0 | 1.81 | `>=53.1.0, <59` |

Sources: [1], [2], [3], [4], [5].
These crates track the "ADBC Libraries 25" release (published 2026-10-21) [6].
The `main` branch already narrowed the arrow range to `>=59, <61` [7].
`adbc_datafusion` and `adbc_snowflake` were not republished for 24 or 25 and lag on arrow 58 [4], [5].

What the Rust crates are [8]:

- An abstract Rust API (`Driver`, `Database`, `Connection`, `Statement` traits) in `adbc_core`.
- A driver manager that "dynamically loads drivers internally and forwards calls appropriately using the C API".
- A driver exporter (`adbc_ffi::export_driver!`) to build a Rust driver as a C-ABI shared library.
- Only a dummy driver lives in the Rust tree (`rust/driver/dummy`) [7].
  There is no Apache-published Rust PostgreSQL or SQLite driver crate on crates.io [9].

Loading drivers (`adbc_driver_manager` 0.25.0) [10], [11]:

- `ManagedDriver::load_static` for a driver linked at build time, statically or dynamically.
- `load_dynamic_from_name` / `load_dynamic_from_filename` via `dlopen`/`LoadLibrary` (`libloading`).
- `load_from_name` resolves a name, a filename, or a TOML driver manifest, searching directories selected by `LoadFlags` plus optional extra search paths; it also supports `profile://` connection profiles.
- Thread safety: the main types "can be used across threads though all of their operations are serialized under the hood" [10].

### Drivers and their implementation languages

The ADBC docs state that drivers "are typically built, distributed, and used as shared libraries" loaded at runtime by a client library [12].
Selected drivers from the official table [12]:

| Driver | Maintainer | Implementation | Evidence |
| --- | --- | --- | --- |
| PostgreSQL | ASF | C/C++ (`c/driver/postgresql/*.cc`) | [12], [13] |
| SQLite | ASF | C/C++ (`c/driver/sqlite/sqlite.cc`, `statement_reader.c`) | [12], [13] |
| Flight SQL | ASF | Go (`go/driver/flightsql`) | [12], [13] |
| DuckDB | Vendor | built into DuckDB itself (C++) | [12] |
| BigQuery | Foundry | Go and C# trees in one repo | [14] |
| Snowflake | Foundry | Go and C# trees in one repo | [14] |
| MySQL, Trino | Foundry | Go (GitHub primary language) | [14] |
| DataFusion | Foundry | Rust | [14] |
| ClickHouse | Vendor | Rust (`adbc_clickhouse` 0.1.2, arrow `^58`) | [9], [14] |

Other listed drivers include Cassandra, chDB, Databricks, Druid, Exasol, Firebolt, MotherDuck, SQL Server, Presto, DuckDB Quack, Redshift, SingleStore and Spark [12].
"Foundry" means the community ADBC Driver Foundry (adbc-drivers.org); the ADBC project says it "focuses primarily on the ADBC standard and client libraries, not on developing drivers and shipping driver binaries" [12].

### Distribution

- Prebuilt binaries come from an ADBC driver registry hosted by Columnar, "available for Windows (amd64), macOS (arm64), and Linux (amd64 and arm64), and are code-signed and notarized by Columnar" [12].
  No macOS x86_64 and no iOS builds are listed [12].
- The `dbc` CLI (Columnar, Go, Apache-2.0, latest v0.3.1 published 2026-10-01) installs "both the driver's shared library and its driver manifest" by slug, e.g. `dbc install postgresql` [12], [15].
  The registry and `dbc` "are maintained independently of the Apache Arrow project" [12].
- Apache-maintained drivers are also on PyPI, conda-forge and CRAN [12].

### Is ADBC-first practical for a Rust binary today?

Facts that bear on it:

- The Rust side is a driver manager plus an API; the PostgreSQL and SQLite drivers that matter for Phase 1 and 2 are C/C++ shared libraries [12], [13].
- Using them from a single Rust binary means either shipping the `.dylib`/`.so` next to the binary and loading it at runtime, or building the C/C++ driver in a build script and using `load_static`.
  No crate on crates.io packages the ASF PostgreSQL or SQLite driver for Rust [9].
- Prebuilt registry binaries do not cover macOS x86_64 or iOS [12].
  Loading a separately downloaded driver library inside an iOS app: not verified, and no iOS builds exist to try.
- The arrow range of the core crates (`>=58, <61`) currently overlaps arrow 60, so the type-level coupling is fine today [1].
- Every query crosses the C ABI (Arrow C Data / C Stream Interface), which is zero-copy by design (section 1, source 10).

Packaging cost, stated plainly: an ADBC-first design adds a second artifact per database per platform, a code-signing and notarization step for each on macOS, a discovery mechanism (manifests or explicit paths), and a dependency on Columnar's registry or on building the C/C++ drivers from source.

Sources:

1. https://crates.io/api/v1/crates/adbc_core and https://crates.io/api/v1/crates/adbc_core/0.25.0/dependencies (checked 2026-12-15)
2. https://crates.io/api/v1/crates/adbc_driver_manager/0.25.0/dependencies (checked 2026-12-15)
3. https://crates.io/api/v1/crates/adbc_ffi/0.25.0/dependencies (checked 2026-12-15)
4. https://crates.io/api/v1/crates/adbc_datafusion/0.23.0/dependencies (checked 2026-12-15)
5. https://crates.io/api/v1/crates/adbc_snowflake/0.23.0/dependencies (checked 2026-12-15)
6. https://api.github.com/repos/apache/arrow-adbc/releases (checked 2026-12-15)
7. https://github.com/apache/arrow-adbc/blob/main/rust/Cargo.toml and https://github.com/apache/arrow-adbc/tree/main/rust/driver (checked 2026-12-15)
8. https://github.com/apache/arrow-adbc/blob/main/rust/README.md (checked 2026-12-15)
9. https://crates.io/api/v1/crates?q=adbc (search listing; checked 2026-12-15)
10. https://docs.rs/adbc_driver_manager/0.25.0/adbc_driver_manager/ (checked 2026-12-15)
11. https://github.com/apache/arrow-adbc/blob/apache-arrow-adbc-25/rust/driver_manager/src/lib.rs (checked 2026-12-15)
12. https://github.com/apache/arrow-adbc/blob/main/docs/source/driver/index.rst (checked 2026-12-15)
13. https://github.com/apache/arrow-adbc/tree/apache-arrow-adbc-25/c/driver and https://github.com/apache/arrow-adbc/tree/apache-arrow-adbc-25/go/driver/flightsql (checked 2026-12-15)
14. https://api.github.com/repos/adbc-drivers/bigquery, .../snowflake, .../mysql, .../trino, .../datafusion, https://api.github.com/repos/ClickHouse/adbc_clickhouse (language and contents; checked 2026-12-15)
15. https://github.com/columnar-tech/dbc/releases (checked 2026-12-15)

## 4. SQLite: rusqlite vs sqlx

### rusqlite

| Field | Value |
| --- | --- |
| Latest | 0.44.0, released 2026-12-10 [1] |
| License | MIT [1] |
| MSRV | 1.89.0 [1] |
| Native crate | `libsqlite3-sys` 0.41.0 (`^0.41.0`), `links = "sqlite3"` [2], [3] |
| Bundled SQLite | 3.55.0 as of rusqlite 0.44.0 / libsqlite3-sys 0.41.0 [4], [5] |
| Minimum system SQLite | 3.45.3 when not bundled [4] |

- `bundled` "uses a bundled version of SQLite", compiled from C source [4].
- Read-only open: `Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | ...)`; `SQLITE_OPEN_READ_ONLY` is documented as "The database is opened in read-only mode", erroring if the file does not exist [6], [7].
  The default flags are `READ_WRITE | CREATE | URI | NO_MUTEX`, so read-only must be explicit [7].
  `SQLITE_OPEN_NOFOLLOW` (reject symlinks) is also available [7].
- `Statement::readonly()` "Returns true if the statement is read only" (wraps `sqlite3_stmt_readonly`), usable as a second check before execution [8].
- Cancellation: `Connection::get_interrupt_handle()` returns an `InterruptHandle` "that can be used to interrupt long-running queries from another thread" [6].
- Thread safety: `Connection` is `Send` and `!Sync`; "Rusqlite enforces thread-safety at compile time" and opens with `SQLITE_OPEN_NO_MUTEX` by default [6].
- Arrow: rusqlite has no Arrow output; RecordBatches must be built by the caller [6].
- Maintenance: four minor releases between 2026-10-24 and 2026-12-10 [1]; repository pushed 2026-12-13 [9].
- iOS: not verified for `bundled` builds.

### sqlx (SQLite)

| Field | Value |
| --- | --- |
| Latest `sqlx` | 0.9.1, released 2026-11-18 [10] |
| License | MIT OR Apache-2.0 [10] |
| MSRV | 1.94.0 [10] |
| Native crate | `sqlx-sqlite` 0.9.1 requires `libsqlite3-sys >=0.30.1, <0.41.0` [11] |

- `SqliteConnectOptions::read_only(bool)` and `immutable(bool)` exist [12].
- Interrupt/cancel support for SQLite in sqlx: not verified.
- Compatibility conflict: `rusqlite` 0.44.0 needs `libsqlite3-sys ^0.41.0`, while `sqlx-sqlite` 0.9.1 needs `<0.41.0` [2], [11].
  Because `libsqlite3-sys` declares `links = "sqlite3"` [3], Cargo allows only one version in a graph, so these two latest releases cannot be used in the same workspace build.
  Anything else that pins `libsqlite3-sys` (for example `connectorx` 0.4.6 with `rusqlite ^0.37`, section 5) joins the same constraint [13].

Sources:

1. https://crates.io/api/v1/crates/rusqlite (checked 2026-12-15)
2. https://crates.io/api/v1/crates/rusqlite/0.44.0/dependencies (checked 2026-12-15)
3. https://github.com/rusqlite/rusqlite/blob/master/libsqlite3-sys/Cargo.toml (checked 2026-12-15)
4. https://github.com/rusqlite/rusqlite/blob/master/README.md (checked 2026-12-15)
5. https://github.com/rusqlite/rusqlite/blob/master/libsqlite3-sys/sqlite3/sqlite3.h (`SQLITE_VERSION`; checked 2026-12-15)
6. https://docs.rs/rusqlite/0.44.0/rusqlite/struct.Connection.html (checked 2026-12-15)
7. https://docs.rs/rusqlite/0.44.0/rusqlite/struct.OpenFlags.html (checked 2026-12-15)
8. https://github.com/rusqlite/rusqlite/blob/master/src/statement.rs (checked 2026-12-15)
9. https://api.github.com/repos/rusqlite/rusqlite (checked 2026-12-15)
10. https://crates.io/api/v1/crates/sqlx (checked 2026-12-15)
11. https://crates.io/api/v1/crates/sqlx-sqlite/0.9.1/dependencies (checked 2026-12-15)
12. https://github.com/launchbadge/sqlx/blob/main/sqlx-sqlite/src/options/mod.rs (checked 2026-12-15)
13. https://crates.io/api/v1/crates/connectorx/0.4.6/dependencies (checked 2026-12-15)

## 5. PostgreSQL in Rust

| Crate | Latest | Released | License | MSRV |
| --- | --- | --- | --- | --- |
| `tokio-postgres` | 0.7.19 | 2026-12-03 | MIT OR Apache-2.0 | 1.85 |
| `postgres` (sync wrapper) | 0.19.15 | 2026-12-03 | MIT OR Apache-2.0 | 1.85 |
| `sqlx` | 0.9.1 | 2026-11-18 | MIT OR Apache-2.0 | 1.94.0 |

Sources: [1], [2], [3].

tokio-postgres:

- Cancellation: `Client::cancel_token()` "Constructs a cancellation token that can later be used to request cancellation of a query"; the older `cancel_query` is deprecated since 0.6.0 [4].
- Streaming: `query_raw` / `query_typed_raw` return a `RowStream` rather than a `Vec<Row>` [4].
- Binary protocol: the extended-query path binds with result format code `1` (binary) for all columns (`frontend::bind(..., Some(1), ...)` in `query.rs`) [5].
  `simple_query` returns text, per its docs [4].
- `copy_out` streams `COPY TO STDOUT`; a `binary_copy` module exists [4], [6].
- Maintenance: repository pushed 2026-12-05 [7].

sqlx (Postgres): server-side query cancellation support: not verified (no primary source found).

Arrow-native PostgreSQL options:

| Option | Latest | Arrow | Status and caveats |
| --- | --- | --- | --- |
| ADBC PostgreSQL driver | ADBC 25 | via C Data Interface | ASF-maintained, C/C++, shared library (section 3) [8] |
| `connectorx` | 0.4.6 (2026-09-18), MIT | `arrow ^56` (optional), `datafusion ^50.3`, `sqlparser ^0.37` | Arrow and sqlparser are several majors behind current [9], [10] |
| `pgpq` | 0.12.0 (2026-08-15), MIT | `arrow-array ^59` | Encodes Arrow into Postgres binary COPY ("Stream Apache Arrow RecordBatches into Postgres"); write direction only, not a reader [9], [11] |
| `datafusion-table-providers-postgres` | 0.16.0 (2026-12-08), Apache-2.0 | `arrow ^60.1` | Built on `tokio-postgres ^0.7` and `datafusion ^56.0`; a DataFusion `TableProvider`, so it brings DataFusion along [9], [12] |

### Verified in this repository (2026-12-15)

These facts were checked against the crates the core's `postgres` feature builds, as locked in `Cargo.lock` (`tokio-postgres` 0.7.19, `tokio` 1.54.2, `tokio-postgres-rustls` 0.14.0, `rustls` 0.23.49, `webpki-roots` 1.0.12, `aws-lc-rs` 1.20.0, `aws-lc-sys` 0.48.0), and against two crates fetched only for comparison (`postgres` 0.19.15, `postgres-native-tls` 0.5.2), with the evidence named on each line.
Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`.
Test names are tests of `noetaxis-core`, run with `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-core --no-default-features --features postgres`.
[ADR 0009](../decisions/0009-postgresql-connector.md) records the decisions these facts support.

- The published MSRVs are 1.85 for `tokio-postgres` 0.7.19, `postgres` 0.19.15 and `tokio` 1.54.2, and 1.71 for `rustls` 0.23.49 and `webpki-roots` 1.0.12 (the `rust-version` field of each `Cargo.toml`).
- The synchronous `postgres` wrapper builds a current-thread runtime and calls `block_on` on the calling thread when it connects (`postgres-0.19.15/src/config.rs`, lines 460 to 465), and on every later call (`postgres-0.19.15/src/connection.rs`, `Connection::block_on`, lines 51 to 66); tokio panics with "Cannot start a runtime from within a runtime" when `block_on` runs on a thread that drives a runtime (`tokio-1.54.2/src/runtime/context/runtime.rs`, line 69).
- `tokio_postgres::Config` defaults to `SslMode::Prefer` (`tokio-postgres-0.7.19/src/config.rs`, line 256), its `SslMode` has only `Disable`, `Prefer` and `Require` (lines 46 to 53), and `Prefer` continues in plain text when the server declines TLS, while `Require` fails (`tokio-postgres-0.7.19/src/connect_tls.rs`, lines 22 to 47).
  Certificate and host-name verification are left to the TLS connector.
- `tokio-postgres-rustls` 0.14.0 hands the URL's host name to rustls as the `ServerName` to verify (`tokio-postgres-rustls-0.14.0/src/lib.rs`, line 70), and selects the crypto provider only through its `aws-lc-rs` or `ring` feature (`tokio-postgres-rustls-0.14.0/Cargo.toml`, `[features]`).
- rustls 0.23.49 marks `rustls::crypto::ring::default_provider` `#[deprecated(since = "0.23.48", note = "no support for post-quantum algorithms")]` (`rustls-0.23.49/src/crypto/ring/mod.rs`, line 32).
- `aws-lc-sys` 0.48.0 builds with the `cc` crate unless a FIPS build, a no-assembly build, a sanitizer, required bindgen or `AWS_LC_SYS_CMAKE_BUILDER` selects CMake (`aws-lc-sys-0.48.0/builder/main.rs`, lines 865 to 898), and ships `cc` build descriptions for Linux x86_64 and Apple targets (`aws-lc-sys-0.48.0/builder/cc_builder/`).
  The local build took the `cc` path (its `out` directory holds the `cc` crate's object files and no `CMakeCache.txt`); the machine also has CMake, so this does not prove CMake is unnecessary.
- `postgres-native-tls` 0.5.2 depends on `native-tls` 0.2, which uses OpenSSL on every target that is neither Windows nor Apple, Security.framework on Apple targets and SChannel on Windows (`native-tls-0.2.18/Cargo.toml`, its `target.'cfg(...)'.dependencies` tables).
- `TransactionBuilder::read_only(true)` starts the transaction with `START TRANSACTION READ ONLY` (`tokio-postgres-0.7.19/src/transaction_builder.rs`, `start`, lines 65 to 93), and `Transaction::bind` and `Transaction::query_portal` fetch a prepared statement's rows at most `max_rows` at a time (`tokio-postgres-0.7.19/src/transaction.rs`, lines 214 and 246); `max_batch_rows_bounds_every_batch` passes through them.
- The driver's connection task logs every server notice through the `log` facade at `info` level (`tokio-postgres-0.7.19/src/connection.rs`, line 351), and its `Config` redacts the password in its own `Debug` output (`tokio-postgres-0.7.19/src/config.rs`, lines 765 to 777).
  `a_password_in_the_url_never_appears` and the other tests in `tests/postgres_redaction.rs` capture those log records.
- PostgreSQL 18.7 (the `postgres:18.7` image; `SHOW server_version` prints `18.7 (Debian 18.7-1.pgdg13+5)`) refuses a write inside a read-only transaction with SQLSTATE 25006, also through a function or `nextval` (`the_read_only_transaction_refuses_a_write_the_client_check_accepts`), and its rollback undoes `set_config(..., false)` (`a_session_setting_changed_by_a_function_does_not_outlive_the_query`).
- A session-level advisory lock taken inside a read-only transaction survives its rollback: on the fixture server, `START TRANSACTION READ ONLY; SELECT pg_advisory_lock(424242); ROLLBACK;` left one advisory lock of the session in `pg_locks`.
- `ssl` can be switched on in a running `postgres:18.7` container with `ALTER SYSTEM SET ssl = on` and `pg_reload_conf()`, after installing a certificate and key in the data directory (`scripts/postgres-fixture.sh enable-tls`), which `verify_full_connects_encrypted_with_the_test_authority` then uses.

Sources:

1. https://crates.io/api/v1/crates/tokio-postgres (checked 2026-12-15)
2. https://crates.io/api/v1/crates/postgres (checked 2026-12-15)
3. https://crates.io/api/v1/crates/sqlx (checked 2026-12-15)
4. https://docs.rs/tokio-postgres/0.7.19/tokio_postgres/struct.Client.html (checked 2026-12-15)
5. https://github.com/rust-postgres/rust-postgres/blob/master/tokio-postgres/src/query.rs (checked 2026-12-15)
6. https://github.com/rust-postgres/rust-postgres/blob/master/tokio-postgres/src/lib.rs (checked 2026-12-15)
7. https://api.github.com/repos/rust-postgres/rust-postgres (checked 2026-12-15)
8. https://github.com/apache/arrow-adbc/blob/main/docs/source/driver/index.rst (checked 2026-12-15)
9. https://crates.io/api/v1/crates/connectorx, https://crates.io/api/v1/crates/pgpq, https://crates.io/api/v1/crates/datafusion-table-providers-postgres (checked 2026-12-15)
10. https://crates.io/api/v1/crates/connectorx/0.4.6/dependencies (checked 2026-12-15)
11. https://github.com/adriangb/pgpq/blob/main/README.md and https://crates.io/api/v1/crates/pgpq/0.12.0/dependencies (checked 2026-12-15)
12. https://crates.io/api/v1/crates/datafusion-table-providers-postgres/0.16.0/dependencies (checked 2026-12-15)

## 6. sqlparser-rs (`sqlparser`)

| Field | Value |
| --- | --- |
| Latest | 0.64.0, released 2026-11-09 [1] |
| License | Apache-2.0 [1] |
| MSRV | none published [1] |
| Cadence | 0.59 (2025-09-24), 0.60 (2025-12-07), 0.61 (2026-02-10), 0.62 (2026-05-07), 0.63 (2026-09-13), 0.64 (2026-11-09) [1] |

Dialect modules in v0.64.0: ANSI, BigQuery, ClickHouse, Databricks, DuckDB, Generic, Hive, MS SQL, MySQL, Oracle, PostgreSQL, Redshift, Snowflake, Spark, SQLite, Teradata [2].

Known limits, from the README [3]:

- "This crate provides only a syntax parser, and tries to avoid applying any SQL semantics, and accepts queries that specific databases would reject, even when using that Database's specific `Dialect`."
- Round trip is preserved except comments, whitespace and keyword case; "There are still some cases in this crate where different SQL with seemingly similar semantics are represented with the same AST."
- Source locations (`Spanned`) are "Work in Progress".
- Maintainers aim "to facilitate the integration of various features from various contributors, but not to provide the implementations ourselves", so missing syntax is typically a contribution.
- Every 0.x release is semver-breaking by Cargo rules, and DataFusion 56.0.0 pins `sqlparser ^0.63.0`, one release behind latest [4].

Sources:

1. https://crates.io/api/v1/crates/sqlparser (checked 2026-12-15)
2. https://github.com/apache/datafusion-sqlparser-rs/tree/v0.64.0/src/dialect (checked 2026-12-15)
3. https://github.com/apache/datafusion-sqlparser-rs/blob/main/README.md (checked 2026-12-15)
4. https://crates.io/api/v1/crates/datafusion/56.0.0/dependencies (checked 2026-12-15)

## 7. MCP Rust SDK (`rmcp`)

| Field | Value |
| --- | --- |
| Latest | 3.14.0, released 2026-12-14 [1] |
| License | Apache-2.0 (crates.io) [1] |
| MSRV | 1.88 [1] |
| Repository | modelcontextprotocol/rust-sdk [1] |
| Official tier | Rust SDK is listed as "Tier 1" on modelcontextprotocol.io [2] |
| Spec | "implements the stable MCP `2026-07-28` specification while remaining fully compatible with the `2025-11-25` release and earlier versions" [3] |

Transports, per the README table [3]:

- stdio (`transport-io`, client and server).
- Child process client (`transport-child-process`).
- Streamable HTTP server (`transport-streamable-http-server`), exposed as a Tower service mountable on `axum`/`hyper`.
- Streamable HTTP client (`transport-streamable-http-client-reqwest`); a `transport-streamable-http-client-unix-socket` feature also exists [4].
- Worker / in-process (`transport-worker`).

Maturity caveat: 3.0.0 shipped 2026-07-28 and 14 minor releases followed by 2026-12-14, roughly one per week [1].
The API surface moves quickly; pinning to a minor and reading release notes on each bump is warranted.
The GitHub API reports the repository license as `NOASSERTION` [5], so the crates.io `Apache-2.0` value is the one recorded here.
[Section 14](#14-phase-5-mcp-server-2026-12-18) records the version the workspace pins, 3.16.0, its features and what was verified of it.

Sources:

1. https://crates.io/api/v1/crates/rmcp (checked 2026-12-15)
2. https://modelcontextprotocol.io/docs/sdk (checked 2026-12-15)
3. https://github.com/modelcontextprotocol/rust-sdk/blob/main/README.md (checked 2026-12-15)
4. https://crates.io/api/v1/crates/rmcp/3.14.0 (feature list; checked 2026-12-15)
5. https://api.github.com/repos/modelcontextprotocol/rust-sdk (checked 2026-12-15)

## 8. Apache DataFusion (`datafusion`)

| Field | Value |
| --- | --- |
| Latest | 56.0.0, released 2026-11-24 [1] |
| License | Apache-2.0 [1] |
| MSRV | 1.95.0 [1] (above the local `rustc 1.94.1`) |
| Arrow | `arrow ^60.1.0`, `arrow-schema ^60.1.0`, `parquet ^60.1.0` (optional) [2] |
| sqlparser | `^0.63.0` (optional, via `sql` feature) [2] |

- Major cadence: 50.0.0 (2025-09-16), 51 (2025-11-19), 52 (2026-01-12), 53 (2026-03-23), 54 (2026-06-08), 55 (2026-08-18), 56 (2026-11-24) [1].
  Seven majors in about fourteen months, each tied to an arrow major.
- Arrow coupling history: 53.x and 54.x used arrow 58, 55.x used arrow 59, 56.0.0 uses arrow 60 [2], [3].
  DataFusion types (`RecordBatch`, `SchemaRef`) are arrow-rs types, so DataFusion and any crate exchanging batches with it must agree on the arrow major.
- Older DataFusion lines still get releases (54.2.0 and 55.3.0 on 2026-11-17) [1].

Sources:

1. https://crates.io/api/v1/crates/datafusion (checked 2026-12-15)
2. https://crates.io/api/v1/crates/datafusion/56.0.0/dependencies (checked 2026-12-15)
3. https://crates.io/api/v1/crates/datafusion/{53.0.0,54.0.0,54.2.0,55.0.0,55.3.0}/dependencies (checked 2026-12-15)

## 9. Basics (version and license)

| Crate | Latest | Released | License | Note |
| --- | --- | --- | --- | --- |
| `tokio` | 1.54.2 | 2026-12-11 | MIT | |
| `axum` | 0.8.9 | 2026-04-14 | MIT | |
| `serde` | 1.0.230 | 2026-12-08 | MIT OR Apache-2.0 | |
| `clap` | 4.6.10 | 2026-11-24 | MIT OR Apache-2.0 | |
| `tracing` | 0.1.44 | 2025-12-18 | MIT | |
| `thiserror` | 2.0.21 | 2026-09-23 | MIT OR Apache-2.0 | |
| `petgraph` | 0.8.3 | 2025-09-30 | MIT OR Apache-2.0 | |
| `uniffi` | 0.33.0 | 2026-11-25 | MPL-2.0 | Only file-level copyleft license in this list |
| `pyo3` | 0.30.1 | 2026-10-14 | MIT OR Apache-2.0 | |
| `portable-pty` | 0.9.0 | 2025-02-11 | MIT | Lives in the wezterm monorepo; `pty/` still receives commits (latest 2026-11-29) but no crates.io release since 2025-02-11 [2] |

Source for every row except the note: https://crates.io/api/v1/crates/{name} (checked 2026-12-15) [1].

Sources:

1. https://crates.io/api/v1/crates/tokio, .../axum, .../serde, .../clap, .../tracing, .../thiserror, .../petgraph, .../uniffi, .../pyo3, .../portable-pty (checked 2026-12-15)
2. https://api.github.com/repos/wezterm/wezterm/commits?path=pty (checked 2026-12-15)

## 10. Ghostty, libghostty and libghostty-vt

Two different things share the "libghostty" name, and they have different stability:

- `libghostty-vt`: the embeddable terminal emulation library.
  The 1.0 release on 2026-11-06 "means both the library itself and the C ABI are now stable", with semantic versioning, strict ABI promises, libabigail checks in CI and versioned ELF symbols [1].
  Latest is 1.1.0 [2]; the `vt-1.1.0` tag is dated 2026-12-10 [3].
  The stability page says "A program built against one 1.x release keeps working with every later 1.x release"; minor releases may only add functions, types, enum values, and fields at the end of sized structs [4].
  Exclusion: the snapshot byte format "may change in any release" [4].
  Coverage of the Zig API by the stability promise: not stated, so not verified [4].
- `ghostty.h` ("libghostty-internal"): the header in the main repository says "The only consumer of this API is the macOS app", it is "not designed for external use", and "External embedders should instead use `libghostty-vt` or other related packages" [5].
  It defines `GHOSTTY_PLATFORM_MACOS` and `GHOSTTY_PLATFORM_IOS` [5].
  This is the API that includes rendering (Metal) and is not stable.

Scope of libghostty-vt: VT parsing, terminal state (cursor, styles, reflow, scrollback) and renderer state; it "contains no renderer drawing or windowing code; the consumer ... provides its own" [6].
The Ghostling README calls it "a zero-dependency library (not even libc)" [6]; the 1.0 post states there is no copyleft code in its dependency tree [1].

Platforms tested in CI for libghostty-vt 1.0 [1]:

- macOS 13+: x86_64, aarch64.
- iOS 13+: aarch64.
- Linux (glibc, musl): x86_64, aarch64.
- Also FreeBSD, Windows x86_64, Android, and WebAssembly (wasm32 freestanding).

The repository ships examples for C, C++, Zig, WebAssembly and a `swift-vt-xcframework` example [7].

Ghostling: `ghostty-org/ghostling`, MIT, C, "A minimum viable terminal emulator built on top of the libghostty C API" in a single C file using Raylib and a 2D renderer [6], [8].
Its README warns it "isn't meant to be a full featured, daily use terminal" [6].
The 1.0 post cites a terminal in "~1,500 lines of C" as an example [1].

License: Ghostty repository is MIT [9]; libghostty-vt is MIT [1], [2].
Ghostty app latest tag: v1.4.0, tagged 2026-10-27 [9].

Sources:

1. https://mitchellh.com/writing/libghostty-1-0 (checked 2026-12-15)
2. https://lib.ghostty.org/vt/ (checked 2026-12-15)
3. https://api.github.com/repos/ghostty-org/ghostty/git/tags/62d5ea833c7cb469d5c67e75c5c7616433d5b4ba (tag `vt-1.1.0`; checked 2026-12-15)
4. https://lib.ghostty.org/vt/stability.html (checked 2026-12-15)
5. https://github.com/ghostty-org/ghostty/blob/main/include/ghostty.h (checked 2026-12-15)
6. https://github.com/ghostty-org/ghostling/blob/main/README.md (checked 2026-12-15)
7. https://github.com/ghostty-org/ghostty/tree/main/example (checked 2026-12-15)
8. https://api.github.com/repos/ghostty-org/ghostling (checked 2026-12-15)
9. https://api.github.com/repos/ghostty-org/ghostty and its tags `v1.4.0` (checked 2026-12-15)

## 11. "Rex"

Identification: with high but not absolute confidence, "Rex" is **Rex by Superlogical**, a terminal and multiplexer from the company Mitchell Hashimoto announced on 2026-07-29.
The master prompt does not link a source, so this is an inference from the match in description and from the pairing with "Ghostty-inspired infrastructure".

Evidence:

- Superlogical's own page describes sessions that run on a Rex Server on your machine, local or remote, persist through disconnects, and can be resumed from another device; it states "Rex is built directly on libghostty" and that "the team behind Ghostty" built it [1].
- Platforms per that page: native clients for Mac, Windows, iPhone and iPad; server-only for Linux, FreeBSD and Windows; Tailscale and SSH supported natively; "We've published open protocols" so agents and scripts can interact with the terminal [1].
- The App Store listing (seller Superlogical, Inc., free) says sessions "keep running on your computers", pairing is by QR code or host address, and it lists iOS 26.0 / iPadOS 26.0 as minimum; versions 0.1.0 (Nov 25) through 1.0.2 [2].
- Hashimoto's post says Superlogical will build on libghostty "exactly as it was designed to be used", consuming the MIT-licensed components, and that the first product is a terminal multiplexer [3].

This maps directly onto the master prompt's bullets: execution host owns sessions, clients attach, work continues on disconnect, multiple devices.

Not verified:

- Rex's software license. No license statement was found on superlogical.com [1], [4].
  Third-party directories describe it as proprietary and free with self-hosting; these are secondary sources and are not relied on here.
- The protocol specification and its license (secondary sources mention "OSC 7501, Program Status Protocol"; no primary document was found).

Other candidates considered: the search for "Rex" with persistent sessions and multi-device attach surfaced no other project matching the description; unrelated projects named "rex" (a Ruby gem, a SourceForge "REX: Remote EXecution" project) do not match.

Implication: Rex is a design reference, not a dependency.
Any reuse must go through libghostty-vt (MIT) or the published protocols once their license is confirmed.

Sources:

1. https://superlogical.com/rex (checked 2026-12-15)
2. https://apps.apple.com/us/app/rex-by-superlogical/id6813649254 (checked 2026-12-15)
3. https://mitchellh.com/writing/superlogical (checked 2026-12-15)
4. https://superlogical.com/ (checked 2026-12-15)

## 12. Phase 4 crates

The crates the first Phase 4 milestone uses for the `noetaxis-daemon` crate and its binary `noetaxisd`, at the versions `Cargo.lock` resolves; [ADR 0016](../decisions/0016-daemon-crate-boundary-and-process-model.md) records the decisions they support.
`tokio` and `clap` were already pinned in the root manifest; the daemon adds the `rt-multi-thread`, `sync` and `macros` features of `tokio` in its own manifest entry, and `macros` brings in `tokio-macros`.

| Crate | Version | Released | License | MSRV | Source | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| `tokio` | 1.54.2 | 2026-12-11 [1] | MIT [2] | 1.85 [2] | crates.io | 2026-12-17 |
| `tokio-macros` | 2.7.2 | 2026-07-29 [12] | MIT [3] | 1.71 [3] | crates.io | 2026-12-17 |
| `clap` | 4.6.10 | 2026-11-24 [1] | MIT OR Apache-2.0 [4] | 1.85 [4] | crates.io | 2026-12-17 |

The release dates of `tokio` and `clap` are those section 9 records; the release date of `tokio-macros` 2.7.2 was not read in this milestone, and the Phase 4 audit below reads it.
Licenses and MSRVs were read from the `license` and `rust-version` fields of each crate's `Cargo.toml` in the local registry.
None of the MSRVs is above the workspace's 1.89.

Not added in this milestone, so this subsection records no version, license or MSRV for them:

- `tokio-util`, for its cancellation token: a `tokio::sync::watch` channel of one sticky flag already gives the execution host its cancellation, with no new crate.
- `tokio-stream` and `futures`, for a `Stream` of batches: `Execution::next_batch` is an async method over `std::future::poll_fn`, so no stream trait is needed.
- Network and server crates: nothing in this milestone needs them.
  The session protocol milestone below evaluates and adds `axum`, `hyper` and `tokio-tungstenite`; `rustls` listeners, `keyring` and `arrow-ipc` are left to the milestones of remote access, credential storage and result transfer.

### Verified in this repository (2026-12-17)

Each capability of Tokio 1.54.2 that ADR 0016 relies on, with the evidence on each line.
Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`.
Test names are tests of `noetaxis-daemon`, run with `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon`, each inside `#[tokio::test(flavor = "multi_thread")]`.

- `spawn_blocking` runs its closure on a thread of the runtime's blocking pool, not on a worker thread (`tokio-1.54.2/src/task/blocking.rs`, lines 83 to 89), the pool grows up to 512 threads by default (`tokio-1.54.2/src/runtime/builder.rs`, line 324, and its documentation at line 607), and a closure that has started cannot be aborted, while runtime shutdown waits for it (`tokio-1.54.2/src/task/blocking.rs`, lines 106 to 116).
  The execution host runs every connector call of an execution in one such closure; `sqlite_runs_a_query_to_completion`, `duckdb_runs_a_query_to_completion` and `postgres_runs_a_query_to_completion` pass through it without a nested-runtime panic.
- `Sender::blocking_send` of a bounded `mpsc` channel blocks through Tokio's internal `future::block_on`, which panics with "Cannot block the current thread from within a runtime" on a thread that drives a runtime (`tokio-1.54.2/src/sync/mpsc/bounded.rs`, lines 1015 to 1017 and 1046 to 1048; `tokio-1.54.2/src/future/block_on.rs`, lines 4 to 11).
  The execution host sends every batch with it, so `sqlite_streams_a_result_in_several_batches`, `duckdb_streams_a_result_in_several_batches` and `postgres_streams_a_result_in_several_batches`, which assert more than one batch and the total rows, also show the producer runs on a blocking thread.
- A bounded `mpsc` channel holds at most its capacity, and a send waits while it is full until a message is received; a send fails once the receiver is gone (`tokio-1.54.2/src/sync/mpsc/bounded.rs`, lines 111 to 126, `channel` at line 159).
  `Receiver::close` (line 478) closes the channel's semaphore (`tokio-1.54.2/src/sync/mpsc/chan.rs`, lines 262 to 273), which wakes every waiter (`tokio-1.54.2/src/sync/batch_semaphore.rs`, lines 249 to 274), so a sender waiting for capacity returns with an error.
  `sqlite_cancels_a_query_between_batches`, `duckdb_cancels_a_query_between_batches` and `postgres_cancels_a_query_between_batches` cancel a producer that waits on a full hand-off, and it stops without the caller reading.
- `Semaphore` is fair, giving out permits in the order they were requested (`tokio-1.54.2/src/sync/semaphore.rs`, lines 19 to 24); `acquire_owned` waits for a permit, and dropping its future leaves the queue (lines 849 to 853, the method at line 884); `try_acquire_owned` takes one only when it is free (line 999); and dropping an `OwnedSemaphorePermit` returns its permit (lines 1407 to 1411).
  `the_daemon_limit_queues_an_execution_until_a_slot_frees`, `the_source_limit_queues_only_executions_on_the_busy_source`, `cancelling_a_queued_execution_never_opens_its_source` and `dropping_an_undrained_execution_frees_its_slot` assert the queued and running states and the slots freed through the execution's state, never through elapsed time.
- A `watch` channel keeps only the latest value; `Receiver::wait_for` first checks the current value and returns at once when it already matches (`tokio-1.54.2/src/sync/watch.rs`, lines 840 to 855, the method at line 907), and `Sender::send_if_modified` notifies receivers only when its closure reports a change (line 1189).
  The execution's state and schema, and its sticky cancellation flag, are `watch` channels; every test above reads the state through them, and `cancelling_a_queued_execution_never_opens_its_source` shows the flag ends a queued execution.

Sources:

1. Section 9 of this document: https://crates.io/api/v1/crates/tokio and https://crates.io/api/v1/crates/clap (checked 2026-12-15)
2. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.54.2/Cargo.toml`, fields `license` and `rust-version` (checked 2026-12-17)
3. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-macros-2.7.2/Cargo.toml`, fields `license` and `rust-version` (checked 2026-12-17)
4. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/clap-4.6.10/Cargo.toml`, fields `license` and `rust-version` (checked 2026-12-17)

### The workspace store milestone (2026-12-17)

The second Phase 4 milestone adds the state directory, the minted IDs and the workspace store to `noetaxis-daemon`; [ADR 0017](../decisions/0017-workspace-store-and-state-directory.md) and [ADR 0018](../decisions/0018-identity-format-and-event-sequence.md) record the decisions.
It adds one crate to the daemon's dependencies, `getrandom`, pinned once in the root `[workspace.dependencies]` as `getrandom = "0.4"` with no feature.
`getrandom` 0.4.4 was already in `Cargo.lock` through `ahash`, so the pin adds no package.
The daemon also depends on `rusqlite` directly, through the existing root pin, and enables no `rusqlite` feature beyond the pinned `bundled`, `column_decltype` and `hooks`; in particular not `backup`.
`Cargo.lock` still holds exactly one `rusqlite` (0.44.0) and one `libsqlite3-sys` (0.41.0).

| Crate | Version | Released | License | MSRV | Source | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| `getrandom` | 0.4.4 | 2026-12-07 [12] | MIT OR Apache-2.0 [5] | 1.85 [5] | crates.io | 2026-12-17 |

The MSRV is below the workspace's 1.89, so it raises nothing.

Each behavior ADR 0017 and ADR 0018 rely on, with the evidence on each line.
SQLite source lines are in `libsqlite3-sys-0.41.0/sqlite3/sqlite3.c`, the bundled SQLite 3.55.0, relative to the registry directory above; test names are tests of `noetaxis-daemon`, run with `cargo test -p noetaxis-daemon`.

- `getrandom::fill` fills a buffer from the operating system's generator (`getrandom-0.4.4/src/lib.rs`, line 88): on macOS through `CCRandomGenerateBytes` (`src/backends.rs`, lines 132 to 140; `src/backends/apple.rs`, lines 1 to 16), and on Linux through the `getrandom` system call with a `/dev/urandom` fallback for older kernels (`src/backends.rs`, lines 59 to 106; `src/backends/linux_android_with_fallback.rs`, line 1).
  The ID minting uses it for the 80 random bits of every ID; `many_minted_ids_are_distinct` (in `src/id.rs`) mints 100,000 distinct IDs.
- `rusqlite`'s `Connection::set_db_config` and `DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE` are in the `config` module, which no feature gates (`rusqlite-0.44.0/src/config.rs`, lines 28 and 126; `src/lib.rs`, line 120).
  The store disables the checkpoint on close until it has checked the schema version; `a_newer_database_is_refused_with_found_and_supported_versions_and_unchanged_bytes` and `run_refuses_a_newer_schema_store_with_one_error_line_and_unchanged_bytes` show a refused database keeps its bytes and gets no `-wal` file.
- With `synchronous=FULL` in WAL mode, a commit syncs the WAL file; with `NORMAL` it does not (`sqlite3.c`, lines 60889 to 60899, 63988, 64011 to 64014 and 72543 to 72560).
  On macOS a sync is `fsync` unless `PRAGMA fullfsync` is set (lines 45733 to 45738), and the store does not set it; durability across host power loss is not verified.
  `the_store_is_in_wal_mode_with_full_synchronous_and_explicit_settings` reads the settings back, and `commits_of_a_daemon_survive_its_sigkill_and_a_restart_shows_them_unchanged` shows acknowledged commits survive SIGKILL of the process.
- After a WAL restart, the first commit truncates the WAL file to `journal_size_limit`, or to the size of that commit if larger (lines 72564 to 72575); when the last connection closes, the WAL is checkpointed and removed (lines 70859 to 70863).
  `the_wal_stays_within_its_bound_after_a_long_burst_with_an_intermittent_reader` shows the WAL at most 8 MiB after a long burst.
- SQLite's Unix VFS creates the WAL and journal files with the permissions of their database file (lines 48354 to 48368) and the shared memory file likewise (line 46951).
  `state_files_are_owner_only_under_a_permissive_umask` shows the database, `-wal`, `-shm`, lock and backup files at 0600 and the directory at 0700 under umask 000.
- `VACUUM INTO` reads the source database in a read transaction rather than the exclusive one of a plain `VACUUM` (line 166113), refuses an output file that is not empty (lines 166077 to 166084), and lets a read-only connection create and write its output (lines 166025 to 166027).
  `a_backup_taken_under_concurrent_writes_restores_in_a_fresh_state_directory` and `an_online_backup_taken_while_the_daemon_commits_restores_with_the_same_ids_and_seqs` show a backup taken while writes continue restores with every write committed before it began, and `a_backup_refuses_a_destination_with_content` shows a file with content refused unchanged.
- `std::fs::File::try_lock` is stable since Rust 1.89.0, takes an exclusive `flock` with `LOCK_EX` and `LOCK_NB` on Unix, returns `TryLockError::WouldBlock` when another handle holds a lock, and is released when the file is closed (the `std` documentation of `File::try_lock` and `File::lock` shipped with the local rustc 1.94.1 toolchain, `share/doc/rust/html/std/fs/struct.File.html`; the `std` source is not installed locally and was not read).
  `the_lock_is_exclusive_and_names_the_state_directory`, `the_lock_is_released_when_dropped` and `a_second_daemon_on_a_held_state_directory_exits_with_one_error_line` show the exclusion, and the restart in `commits_of_a_daemon_survive_its_sigkill_and_a_restart_shows_them_unchanged` shows the kernel releases the lock of a killed process.
  Its behavior on a network filesystem is not verified.

Not added in this milestone: `uuid`, whose version 1 would add a package for what `getrandom` and a fixed encoding give, so its version, license and MSRV are not recorded.

Sources:

5. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/getrandom-0.4.4/Cargo.toml`, fields `license` and `rust-version` (checked 2026-12-17)

### The session protocol milestone (2026-12-17)

The third Phase 4 milestone adds session protocol version 1: the `noetaxis-protocol` crate, the authenticated loopback listener of `noetaxisd` with HTTP requests and a WebSocket event stream, and the `noetaxis daemon` client subcommands.
[ADR 0019](../decisions/0019-local-transport-and-local-authentication.md) records the transport and the local authentication, and [ADR 0020](../decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md) the event stream, snapshot, replay, idempotency and retention.
It pins seven crates once in the root `[workspace.dependencies]`, at the versions `Cargo.lock` resolves:

| Crate | Version | Released | License | MSRV | Source | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| `axum` | 0.8.9 | 2026-04-14 [6] | MIT [7] | 1.80 [7] | crates.io | 2026-12-17 |
| `hyper` | 1.13.1 | 2026-12-07 [6] | MIT [7] | 1.63 [7] | crates.io | 2026-12-17 |
| `hyper-util` | 0.1.22 | 2026-12-09 [6] | MIT [7] | 1.85 [7] | crates.io | 2026-12-17 |
| `http-body-util` | 0.1.5 | 2026-08-12 [6] | MIT [7] | 1.61 [7] | crates.io | 2026-12-17 |
| `subtle` | 2.6.1 | 2024-06-24 [6] | BSD-3-Clause [7] | not declared, edition 2018 [7] | crates.io | 2026-12-17 |
| `tokio-tungstenite` | 0.29.0 | 2026-03-17 [6] | MIT [7] | 1.63 [7] | crates.io | 2026-12-17 |
| `futures-util` | 0.3.34 | 2026-08-11 [6] | MIT OR Apache-2.0 [7] | 1.71 [7] | crates.io | 2026-12-17 |
| `getrandom` | 0.4.4 | 2026-12-07 [6] | MIT OR Apache-2.0 [5] | 1.85 [5] | crates.io | 2026-12-17 |

`getrandom` is the pin of the store milestone above, unchanged; its row is repeated because this milestone gives it two more uses, the daemon's local token and the client's generated idempotency keys.
`tungstenite` 0.29.0 (released 2026-03-17 [6], MIT OR Apache-2.0, MSRV 1.71 [7]) comes in with `tokio-tungstenite` and is not pinned on its own.
None of the MSRVs is above the workspace's 1.89, so `rust-version` stays 1.89.

Where each crate is used, with the features its manifest entry enables:

- `axum`: the daemon, with `default-features = false` and the features `http1`, `json`, `tokio` and `ws`; its `ws` feature brings in `tokio-tungstenite`.
- `hyper`: the daemon (`server`, `http1`), and the daemon's tests and the CLI (`client`, `http1`).
- `hyper-util`: the daemon (`tokio`, `service`), and the daemon's tests and the CLI (`tokio`).
- `http-body-util`: the daemon's tests and the CLI, to send and read bodies.
- `subtle`: the daemon, for the token comparison; it was already in `Cargo.lock` through `rustls`.
- `tokio-tungstenite`: the daemon's tests and the CLI, with the `handshake` feature; the daemon reaches it only through axum's `ws`.
- `futures-util`: the CLI, with `default-features = false` and the `sink` feature, for `StreamExt` and `SinkExt` on the WebSocket; it was already in `Cargo.lock` through `tokio-postgres`.
- `noetaxis-protocol` itself depends only on `serde`, `serde_json` and `thiserror` through the existing pins, so no server, runtime or store crate reaches it.

Each capability ADR 0019 and ADR 0020 rely on, with the evidence on each line.
Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`.
Test names are tests of `noetaxis-daemon`, run with `cargo test -p noetaxis-daemon`, unless they name `noetaxis-cli`, whose tests run with `cargo test --workspace`.

- A Tokio `TcpListener` binds an address with port 0 and reports the port the operating system chose through `local_addr` (`tokio-1.54.2/src/net/tcp/listener.rs`, `bind` at line 102 and `local_addr` at line 332).
  `run` receives that address from the listener task through `oneshot::Receiver::blocking_recv` on its main thread, which drives no runtime (`tokio-1.54.2/src/sync/oneshot.rs`, line 1240), so no `block_on` runs in the daemon.
  `the_readiness_line_names_a_loopback_address_that_accepts_protocol_connections` (`tests/protocol.rs`) reads the printed address and connects to it, and every daemon test listens on `127.0.0.1:0` on its own port.
- axum serves on a Tokio `TcpListener` by wrapping each accepted stream in `TokioIo` and the router in `TowerToHyperService` and calling hyper's `serve_connection_with_upgrades` (`axum-0.8.9/src/serve/mod.rs`, lines 367 to 396; the `Listener` for `TcpListener` in `src/serve/listener.rs`, line 26).
  The daemon's accept loop in `crates/noetaxis-daemon/src/transport.rs` does the same per connection with hyper's HTTP/1.1 `serve_connection` (`hyper-1.13.1/src/server/conn/http1.rs`, line 470) and `with_upgrades` (line 201), `TowerToHyperService` (`hyper-util-0.1.22/src/service/glue.rs`, line 19) and `TokioIo` (`hyper-util-0.1.22/src/rt/tokio.rs`, line 78), over a router that is a Tower service on any request body (`axum-0.8.9/src/routing/mod.rs`, line 569) made per connection with `Router::with_state` (line 408).
  Every test of `tests/protocol.rs` and `tests/events.rs` sends its requests through it.
- The `Authorization` header is read before any route or upgrade: `Router::layer` wraps the routes, the fallback router and the catch-all fallback alike (`axum-0.8.9/src/routing/mod.rs`, lines 303 to 315), `middleware::from_fn_with_state` makes the token check such a layer (`axum-0.8.9/src/middleware/from_fn.rs`, line 164), and `method_not_allowed_fallback` (`routing/mod.rs`, line 374) answers a wrong method through the same layer.
  The WebSocket upgrade is an extractor that reads the handshake headers from the request parts and takes hyper's `OnUpgrade` from their extensions (`axum-0.8.9/src/extract/ws.rs`, lines 449 and 495), so the layer refuses an upgrade before it happens.
  `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it` (`tests/protocol.rs`) and `event_stream_upgrades_without_a_valid_local_token_are_refused_before_upgrading` (`tests/events.rs`) show every route, the fallback and the upgrade answered 401 without a valid token.
- The upgrade is answered with status 101 (`axum-0.8.9/src/extract/ws.rs`, line 388) and runs its callback on the upgraded connection (`on_upgrade`, line 347); `max_message_size` and `max_frame_size` (lines 195 and 201) bound what a client can send.
  A close frame carries a code and a reason (`CloseFrame`, line 741, the standard codes from line 1031), and tungstenite answers a peer's close with a close of its own (`tungstenite-0.29.0/src/protocol/mod.rs`, `do_close` from line 718, the reply at line 735).
  `a_refused_subscription_gets_a_structured_answer_and_the_matching_close`, `a_cursor_older_than_retention_is_told_to_resnapshot_and_then_follows_from_a_snapshot` and `a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up` (`tests/events.rs`) read the protocol's close codes and reasons from the closes they receive, and `service::stream::tests::each_end_closes_the_stream_with_its_reason` maps each end to its reason.
- A client keeps one HTTP/1.1 connection across requests with hyper's client connection (`hyper-1.13.1/src/client/conn/http1.rs`, `handshake` at line 150, `ready` at line 175, `send_request` at line 230) and reads each body with `BodyExt::collect` (`http-body-util-0.1.5/src/lib.rs`, line 103).
  The CLI does so on a current-thread Tokio runtime (`tokio-1.54.2/src/runtime/builder.rs`, `new_current_thread` at line 278), and the daemon's test harness `tests/daemon_support/mod.rs` does the same.
- A WebSocket client handshake runs on any stream with any request (`tokio-tungstenite-0.29.0/src/lib.rs`, `client_async` at line 81), the request being a plain `http::Request` that can carry custom headers such as `Authorization` (`impl IntoClientRequest for Request`, `tungstenite-0.29.0/src/client.rs`, line 262); an answer other than 101 is `Error::Http` with the response (`tungstenite-0.29.0/src/handshake/client.rs`, line 223; `src/error.rs`, line 71), so a client reads the structured refusal from its body.
  The resulting `WebSocketStream` is a `Stream` and a `Sink` of messages (`tokio-tungstenite-0.29.0/src/lib.rs`, lines 285 and 327), which the CLI drives with `StreamExt::next` (`futures-util-0.3.34/src/stream/stream/mod.rs`, line 273) and `SinkExt::send` (`futures-util-0.3.34/src/sink/mod.rs`, line 220).
  `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it` (`tests/protocol.rs`) performs the handshake with and without the token, and `noetaxis-cli` `tests/daemon_client.rs` `follow_prints_live_events_and_replays_from_a_cursor_after_a_restart_each_once` and `a_wrong_token_file_gives_one_authentication_error_line` drive the client's handshake against a real daemon.
- `subtle`'s `ConstantTimeEq for [T]` (`subtle-2.6.1/src/lib.rs`, line 289) compares two slices in time independent of their content and returns early only when their lengths differ; `LocalToken::verify` compares the presented token with it.
  `local_auth::tests::only_the_same_token_verifies` checks it accepts only the same token, and `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it` refuses a wrong, truncated or extended token.
- `getrandom::fill` (`getrandom-0.4.4/src/lib.rs`, line 88), whose operating system sources the store milestone above lists, draws the 32 bytes of the local token and the 16 bytes of a generated idempotency key.
  `local_auth::tests::a_minted_token_is_256_random_bits_in_lowercase_hex` and the `noetaxis-cli` unit test `daemon_client::tests::generated_keys_are_valid_and_distinct` exercise it.
- Tokio's bounded `mpsc` channel, `watch` channel and `interval` give the event stream its queue, its advanced signal and its periodic check: `Sender::try_send` fails with `TrySendError::Full` instead of waiting (`tokio-1.54.2/src/sync/mpsc/bounded.rs`, line 924), `send` waits for capacity (line 816), `Receiver::recv` is cancel safe (line 199); `watch::Receiver::borrow_and_update` marks a value seen (`tokio-1.54.2/src/sync/watch.rs`, line 676), `changed` completes for any later change (line 836), and `Sender::send_if_modified` changes the value also when no receiver exists (line 1189); `time::interval` (`tokio-1.54.2/src/time/interval.rs`, line 73) with `MissedTickBehavior::Delay` (line 283) paces a check without bursts.
  `snapshot_then_follow_under_concurrent_writers_receives_every_later_event_once_in_order`, `a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up` and `every_streamed_event_is_already_stored_and_commits_from_beside_the_daemon_reach_the_stream` (`tests/events.rs`) and `service::tests::the_advanced_signal_only_rises_and_wakes_its_watchers_when_it_does` exercise them.

Not added in this milestone, so this subsection records no version, license or MSRV for them:

- A Unix domain socket listener needs no crate, and is rejected in ADR 0019 because a socket path under a long state directory does not fit `sun_path`.
- A gRPC stack, rejected in ADR 0019 for code generation and HTTP/2 around a handful of JSON messages.
- A file notification crate, for commits of other processes: ADR 0020 reads the store periodically instead.
- A hash crate, for request fingerprints: ADR 0020 stores the canonical JSON text of the request itself.

Sources:

6. https://crates.io/api/v1/crates/axum/0.8.9, .../hyper/1.13.1, .../hyper-util/0.1.22, .../http-body-util/0.1.5, .../subtle/2.6.1, .../tokio-tungstenite/0.29.0, .../tungstenite/0.29.0, .../futures-util/0.3.34 and .../getrandom/0.4.4, field `created_at` (checked 2026-12-17)
7. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/{axum-0.8.9,hyper-1.13.1,hyper-util-0.1.22,http-body-util-0.1.5,subtle-2.6.1,tokio-tungstenite-0.29.0,tungstenite-0.29.0,futures-util-0.3.34}/Cargo.toml`, fields `license`, `rust-version` and `edition` (checked 2026-12-17)

### The source registry milestone: logging and secret storage (2026-12-17)

The fourth Phase 4 milestone gives `noetaxisd run` a structured log with redaction and a secret backend for source credentials; the credentials and secret storage ADR of this milestone (0021) records the decisions.
It pins three crates once in the root `[workspace.dependencies]`, at the versions `Cargo.lock` resolves:

| Crate | Version | Released | License | MSRV | Source | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| `tracing` | 0.1.44 | 2025-12-18 [8] | MIT [9] | 1.65.0 [9] | crates.io | 2026-12-17 |
| `tracing-subscriber` | 0.3.23 | 2026-03-13 [8] | MIT [9] | 1.65.0 [9] | crates.io | 2026-12-17 |
| `security-framework` | 3.7.0 | 2026-02-20 [8] | MIT OR Apache-2.0 [9] | 1.85 [9] | crates.io | 2026-12-17 |

They bring in six crates that are not pinned on their own: `tracing-core` 0.1.36 (2025-12-18, MIT, MSRV 1.65.0), `sharded-slab` 0.1.7 (2023-10-04, MIT, MSRV 1.42.0), `thread_local` 1.1.10 (2026-07-10, MIT OR Apache-2.0, MSRV 1.63) and `lazy_static` 1.5.1 (2026-10-01, MIT OR Apache-2.0, no MSRV declared) through `tracing-subscriber`'s `registry` feature, and `security-framework-sys` 2.17.0 (2026-02-20, MIT OR Apache-2.0, MSRV 1.70) and `core-foundation` 0.10.1 (2025-05-26, MIT OR Apache-2.0, MSRV 1.65) through `security-framework` [8] [9].
`core-foundation-sys` 0.8.7, `bitflags` and `libc` were already in `Cargo.lock`.
None of the MSRVs is above the workspace's 1.89, so `rust-version` stays 1.89.

Where each crate is used, with the features its manifest entry enables:

- `tracing`: the daemon, with `default-features = false` and only `std`; without `attributes` it brings in no procedural macro, and without `log` or `log-always` it never forwards to the `log` crate (`tracing-0.1.44/Cargo.toml`, the `[features]` table).
- `tracing-subscriber`: the daemon, with `default-features = false` and only `fmt`, which enables `registry` and `std` (`tracing-subscriber-0.3.23/Cargo.toml`, the `[features]` table).
  The default features `ansi`, `smallvec` and `tracing-log` are off, and so are `json` and `env-filter`: the daemon writes its JSON with its own event format and the existing `serde_json`, and filters by one level.
- `security-framework`: the daemon, only under `[target.'cfg(target_os = "macos")'.dependencies]`, with `default-features = false`; the default features `OSX_10_14`, `alpn` and `session-tickets` concern TLS and older macOS releases, which the generic password functions do not need.
  No Linux build compiles it.

Each capability the daemon relies on, with the evidence on each line.
Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`.
Test names are tests of `noetaxis-daemon`, run with `cargo test -p noetaxis-daemon`.

- `tracing_subscriber::fmt()` (`tracing-subscriber-0.3.23/src/fmt/mod.rs`, line 324) builds a subscriber whose `with_max_level` (line 1000) drops every event below a `LevelFilter`, whose `event_format` (line 1031) takes any `FormatEvent` (`src/fmt/format/mod.rs`, line 198), and whose `with_writer` (line 1057) takes any `MakeWriter` (`src/fmt/writer.rs`, line 98), closures returning an `io::Write` included (line 682).
  `logging::tests::records_are_redacted_json_lines_at_their_level_and_above` and `logging::tests::the_default_level_writes_no_info_record` drive that subscriber with the daemon's format and writer.
- The `fmt` layer formats a whole event into one buffer, then asks the `MakeWriter` for a new writer and hands it the buffer in one `write_all` (`tracing-subscriber-0.3.23/src/fmt/fmt_layer.rs`, lines 1017 to 1066).
  So the daemon's redacting writer sees each record whole and a secret never straddles two writers; `logging.rs` relies on it, and `logging::tests::records_are_redacted_json_lines_at_their_level_and_above` shows a registered value and URL userinfo replaced inside the record.
- `SubscriberInitExt::try_init` sets the global default subscriber and installs a `log` bridge only when the `tracing-log` feature is on (`tracing-subscriber-0.3.23/src/util.rs`, lines 61 to 73); `SubscriberBuilder::try_init` goes through it (`src/fmt/mod.rs`, line 503).
  With the feature off, records of crates that log through `log`, such as `tokio-postgres`, are not written.
- The `SystemTime` timer writes the current time as `YYYY-MM-DDTHH:MM:SS.ffffffZ`, RFC 3339 in UTC with microseconds (`tracing-subscriber-0.3.23/src/fmt/time/mod.rs`, line 136; `src/fmt/time/datetime.rs`, lines 222 to 243), into any `fmt::Write` through `Writer::new` (`src/fmt/format/mod.rs`, line 441).
  The daemon's format uses it for the `timestamp` key; `the_most_verbose_level_writes_json_records_without_the_token` (`tests/logging.rs`) checks every record of a real daemon.
- `tracing::subscriber::with_default` sets a subscriber for the current thread only for the duration of a closure (`tracing-0.1.44/src/subscriber.rs`, line 20), so the unit tests above capture records without a global subscriber.
- `security_framework` compiles only for Apple targets (`security-framework-3.7.0/src/lib.rs`, line 1), and its `passwords` module is not gated further (line 40).
  `set_generic_password` adds a generic password of the given service and account and, when one exists (`errSecDuplicateItem`), updates its data instead (`src/passwords.rs`, lines 26 to 29 and 160 to 177); `generic_password` with `PasswordOptions::new_generic_password` reads it (`src/passwords.rs`, line 53; `src/passwords_options.rs`, line 63); `delete_generic_password` deletes it (`src/passwords.rs`, line 63).
  A query or delete that matches nothing fails with `errSecItemNotFound`, -25300 (`src/passwords.rs`, lines 45 and 62; `security-framework-sys-2.17.0/src/base.rs`, line 61), and `Error::code` returns the status (`security-framework-3.7.0/src/base.rs`, line 62).
  The daemon calls these safe functions only; the `unsafe` code is inside the crate.
  `an_item_is_stored_read_back_and_deleted` (`tests/secret_keychain.rs`) stores, replaces, reads and deletes a uniquely named item; it is ignored in the default run and runs on macOS with `cargo test -p noetaxis-daemon --test secret_keychain -- --ignored`.
  It passed on a macOS 26 host on 2026-12-17 without a Keychain prompt; it does not run in CI.
- An error of the Keychain is shown with its message from `SecCopyErrorMessageString` or its status code (`security-framework-3.7.0/src/base.rs`, lines 39 to 83), neither of which holds the password.

Not added in this milestone, so this subsection records no version, license or MSRV for them:

- `keyring`, which would give one API over the macOS Keychain, the Linux Secret Service and the Windows credential store.
  A Linux Secret Service integration and Windows credential storage are non-goals of this milestone, and on Linux the file backend replaces a desktop keyring, so `keyring` would add its backends and their dependencies for one platform that `security-framework`'s safe generic password functions already cover.
- `tracing-log`, the bridge from the `log` crate: nothing the daemon logs goes through `log`, and bridging the records of its dependencies would let a driver's message reach stderr unreviewed.
- `tracing-subscriber`'s `json` feature, with `tracing-serde`: by default its JSON layout puts the message inside `fields` (`tracing-subscriber-0.3.23/src/fmt/format/json.rs`, lines 265 to 272 and 337), and the daemon's own format of a few lines with the existing `serde_json` gives the documented record instead.

Sources:

8. https://crates.io/api/v1/crates/tracing/0.1.44, .../tracing-subscriber/0.3.23, .../tracing-core/0.1.36, .../sharded-slab/0.1.7, .../thread_local/1.1.10, .../lazy_static/1.5.1, .../security-framework/3.7.0, .../security-framework-sys/2.17.0 and .../core-foundation/0.10.1, fields `created_at`, `license` and `rust_version` (checked 2026-12-17)
9. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/{tracing-0.1.44,tracing-core-0.1.36,tracing-subscriber-0.3.23,sharded-slab-0.1.7,thread_local-1.1.10,lazy_static-1.5.1,security-framework-3.7.0,security-framework-sys-2.17.0,core-foundation-0.10.1}/Cargo.toml`, fields `license`, `rust-version` and `edition` (checked 2026-12-17)

### The query milestone: Arrow IPC artifacts and signals (2026-12-17)

The fifth Phase 4 milestone runs SQL blocks through `noetaxisd`, keeps each completed result as an Arrow IPC file, serves it by pages and stops gracefully on SIGTERM and SIGINT; [ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md) and [ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md) record the decisions.
It pins one crate once in the root `[workspace.dependencies]`, at the version `Cargo.lock` resolves, on the workspace's Arrow major 60:

| Crate | Version | Released | License | MSRV | Source | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| `arrow-ipc` | 60.2.0 | 2026-11-21 (section 1) | Apache-2.0 [10] | 1.88 [10] | crates.io | 2026-12-17 |

It brings in one crate that is not pinned on its own, `flatbuffers` 25.12.19 (Apache-2.0, MSRV 1.51 [10]), whose build script brings in `rustc_version` 0.4.1 (MIT OR Apache-2.0, MSRV 1.32 [10]) and `semver` 1.0.28 (MIT OR Apache-2.0, MSRV 1.68 [10]) as build dependencies; their release dates were not read.
`arrow-array`, `arrow-buffer`, `arrow-data`, `arrow-schema` and `arrow-select` were already in `Cargo.lock` at 60.2.0, so `Cargo.lock` still holds one version of each arrow crate.
The daemon also enables Tokio's `signal` feature in its own manifest entry, beside `rt-multi-thread`, `sync` and `macros`; the feature brings in `signal-hook-registry` 1.4.9 (MIT OR Apache-2.0, MSRV 1.26 [10]) on Unix (`tokio-1.54.2/Cargo.toml`, the `signal` feature at line 122 and the dependency at line 1019).
`libc` and `mio` were already in `Cargo.lock`.
None of the MSRVs is above the workspace's 1.89, so `rust-version` stays 1.89.

Where each is used, with the features its manifest entry enables:

- `arrow-ipc`: the daemon, for the artifact files and their pages, and the CLI, to decode the pages `noetaxis daemon artifact page` prints, with `default-features = false`.
  Its default feature set is empty, and the reduced build leaves out its optional `lz4` feature (`lz4_flex`) and the implicit `zstd` feature of its optional `zstd` dependency (`arrow-ipc-60.2.0/Cargo.toml`, the `[features]` table and the `lz4_flex` and `zstd` dependencies), so artifacts and pages are uncompressed and no compression library is compiled.
- Tokio's `signal` feature: the daemon only; the root pin keeps `rt`, `net` and `time`, so the core and the CLI do not compile it.

Each capability ADR 0023 and ADR 0024 rely on, with the evidence on each line.
Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`; the module documentation of `crates/noetaxis-daemon/src/artifact.rs`, "What the Arrow IPC crate was verified to do", lists the same reading.
Test names are tests of `noetaxis-daemon`, run with `cargo test -p noetaxis-daemon`, unless they name `noetaxis-cli`.

- `FileWriter::try_new_with_options` writes the magic and the schema message when it is created (`arrow-ipc-60.2.0/src/writer.rs`, lines 1695 to 1715) and tracks dictionaries with `DictionaryTracker::new(true)` (line 1709), so a dictionary that changes between batches is refused, the file format allowing one dictionary per field.
  `FileWriter::write` (line 1737) writes a batch's new dictionaries and its record batch message and records a footer block for each.
  `FileWriter::finish` (line 1774) writes the end-of-stream marker, the footer flatbuffer with the schema, the dictionary blocks and the record batch blocks, its length and the closing magic, then flushes the writer (line 1813); it does not sync, which is why the daemon syncs the file itself.
  `a_multi_batch_table_round_trips_with_its_batch_rows`, `dictionary_and_nested_columns_from_duckdb_over_fixture_data_survive_the_round_trip` and `an_aborted_or_dropped_writer_leaves_no_file` (`tests/artifact_files.rs`) exercise it.
- `StreamEncoder::encode` (`arrow-ipc-60.2.0/src/writer.rs`, line 1944; the struct at line 1899) encodes the schema message on its first call, then the batch's dictionaries and record batch, with the same default options as `FileWriter`; the artifact writer measures each batch with a fresh one before writing it, so its byte cap is never passed.
  `a_low_byte_cap_truncates_within_the_cap`, `a_byte_cap_below_an_empty_result_is_refused_and_leaves_no_file` (`tests/artifact_files.rs`) and `a_low_row_cap_and_a_low_byte_cap_truncate_within_the_cap_and_a_small_result_is_whole` (`tests/artifacts.rs`) check every kept file within the cap.
- `FileReaderBuilder::build` (`arrow-ipc-60.2.0/src/reader.rs`, line 1318) reads the last ten bytes, the footer and every dictionary block, and no record batch; `FileReader::try_new` (line 1500) goes through it.
  `FileReader::num_batches` (line 1514) answers the footer's count of batches, and `FileReader::set_index` (line 1526) sets the current block, which `maybe_next` (line 1538) then reads alone, so a page reads no batch before its first one.
  `pages_smaller_than_a_batch_and_across_batch_boundaries_equal_the_whole` and `a_page_of_a_file_that_does_not_match_its_record_is_refused` (`tests/artifact_files.rs`), and `a_large_result_read_by_pages_smaller_than_the_artifact_equals_the_direct_result` (`tests/artifacts.rs`), exercise it.
- `StreamWriter::try_new_with_options` writes the schema message when it is created (`arrow-ipc-60.2.0/src/writer.rs`, lines 2104 to 2120), `write` (line 2132) writes each batch, and `finish` (line 2150) writes the end-of-stream marker and flushes (line 2158), so every page is a whole stream with the schema first, and a page with no batch is the schema alone.
  `a_page_past_the_end_is_a_schema_only_stream` (`tests/artifact_files.rs`) and `a_page_at_or_past_the_end_is_a_schema_only_stream` (`tests/artifacts.rs`) decode such pages.
- `StreamReader::try_new` (`arrow-ipc-60.2.0/src/reader.rs`, line 1683) reads the schema message before any batch; the daemon's tests decode every page with it, and so does the CLI (`noetaxis-cli` unit test `daemon_client::tests::a_page_prints_its_header_and_rows_and_an_unreadable_one_is_an_error`).
- Schema and field custom metadata are written to the IPC schema by `IpcSchemaEncoder::schema_to_fb_offset` and `build_field` (`arrow-ipc-60.2.0/src/convert.rs`, lines 94 and 605) and read back by `try_fb_to_schema` (line 198), so `noetaxis.postgres.type` survives a round trip, as do dictionary and nested types: `field_and_schema_metadata_survive_the_round_trip` and `dictionary_and_nested_columns_from_duckdb_over_fixture_data_survive_the_round_trip` (`tests/artifact_files.rs`).
- `std::fs::File::sync_all` is `fcntl(F_FULLFSYNC)` on Apple targets and `fsync` elsewhere (`File::fsync` in `library/std/src/sys/fs/unix.rs` of the local rustc 1.94.1 toolchain, read in its rendered form, `share/doc/rust/html/src/std/sys/fs/unix.rs.html`, lines 1381 to 1393; the plain `std` source is not installed locally).
  The artifact writer, the deletion and the export sync files and directories with it; that a synced file survives a host power loss is not verified.
- `tokio::signal::unix::signal` (`tokio-1.54.2/src/signal/unix.rs`, line 398) registers the process's handler through `signal_hook_registry::register` (line 286) the first time a kind is asked for, and its documentation states that the handler is never unregistered once registered (lines 379 and 380) and that it panics without a current reactor (lines 395 and 396); `noetaxisd run` creates both streams inside `Runtime::enter` (`tokio-1.54.2/src/runtime/runtime.rs`, line 424) before its readiness line.
  `Signal::recv` (line 448) completes for each received signal.
  `sigterm_interrupts_the_running_query_closes_the_stream_going_away_and_exits_0`, `sigint_interrupts_the_running_query_closes_the_stream_going_away_and_exits_0` and `a_second_signal_during_the_shutdown_keeps_the_exit_status_0` (`tests/shutdown.rs`) send the signals to a real `noetaxisd run` with the system's `kill`.
- `Runtime::shutdown_timeout` (`tokio-1.54.2/src/runtime/runtime.rs`, line 457) shuts the workers down and waits at most the given time for the blocking pool (`src/runtime/blocking/pool.rs`, line 314), so a blocking closure that does not end cannot hold the exit back; `noetaxisd run` gives it 5 s after the service shut down, having received the shutdown task's `oneshot` with `blocking_recv` (`tokio-1.54.2/src/sync/oneshot.rs`, line 1240) on its main thread.
  The shutdown tests above assert the exit status 0.

Not added in this milestone, so this subsection records no version, license or MSRV for them:

- `parquet`, for Parquet artifacts: a non-goal of this milestone, and ADR 0023 keeps the engines' batches as they are in the IPC file format.
- `signal-hook` and `ctrlc`, for signals: Tokio's `signal` feature gives both signals as streams on the daemon's runtime, without `unsafe` in the daemon.
- The `lz4` and `zstd` features of `arrow-ipc`, for compressed artifacts: they would compile a compression library for files that stay on the local disk.

Sources:

10. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/{arrow-ipc-60.2.0,flatbuffers-25.12.19,rustc_version-0.4.1,semver-1.0.28,signal-hook-registry-1.4.9}/Cargo.toml`, fields `license` and `rust-version`, and the `[features]` table of `arrow-ipc` (checked 2026-12-17)

### The remote access milestone: TLS and device secrets (2026-12-17)

The sixth Phase 4 milestone gives `noetaxisd` a remote listener that speaks only TLS, device enrollment, device authentication and revocation, and gives the `noetaxis daemon` client a TLS connection pinned to the daemon's certificate fingerprint; [ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md) records the decisions and [the threat model](../security/threat-model.md) what they defend against.
It pins three crates once in the root `[workspace.dependencies]` and uses two pins that already existed, at the versions `Cargo.lock` resolves:

| Crate | Version | Released | License | MSRV | Source | Checked |
| --- | --- | --- | --- | --- | --- | --- |
| `rustls` | 0.23.49 | 2026-12-11 [12] | Apache-2.0 OR ISC OR MIT [11] | 1.71 [11] | crates.io | 2026-12-17 |
| `tokio-rustls` | 0.26.6 | 2026-09-28 [12] | MIT OR Apache-2.0 [11] | 1.71 [11] | crates.io | 2026-12-17 |
| `rcgen` | 0.14.12 | 2026-12-07 [12] | MIT OR Apache-2.0 [11] | 1.88 [11] | crates.io | 2026-12-17 |
| `sha2` | 0.11.3 | 2026-11-30 [12] | MIT OR Apache-2.0 [11] | 1.88, edition 2024 [11] | crates.io | 2026-12-17 |
| `subtle` | 2.6.1 | 2024-06-24 [6] | BSD-3-Clause [7] | not declared, edition 2018 [7] | crates.io | 2026-12-17 |

`rustls` was already pinned, for the PostgreSQL connector, with `default-features = false` and `aws_lc_rs`, `std` and `tls12`, and `subtle` by the session protocol milestone; `tokio-rustls` and `sha2` were already in `Cargo.lock` at these versions through the PostgreSQL driver, so their pins add no package.
`rcgen` is pinned with `default-features = false` and the features `aws_lc_rs` and `pem` only, so it generates keys through `aws-lc-rs` 1.20.0 (ISC AND (Apache-2.0 OR ISC), MSRV 1.71 [11]), the provider `rustls` already uses; its default `ring` feature is off, and `cargo tree -i ring --target all -e normal` prints nothing.
It compiles `pem` 4.0.1 (MIT, MSRV 1.71.0), `yasna` 0.6.0 (MIT OR Apache-2.0, MSRV 1.60) and `time` 0.3.55 (MIT OR Apache-2.0, MSRV 1.88.0) with `deranged` 0.5.9, `num-conv` 0.2.2, `powerfmt` 0.2.1 and `time-core` 0.1.9 (each MIT OR Apache-2.0, MSRV at most 1.88.0) [11]; their release dates were not read.
`Cargo.lock` also gained `x509-parser` 0.18.1 and the crates it depends on, `asn1-rs`, `der-parser`, `oid-registry`, `nom` and others, for `rcgen`'s optional `x509-parser` feature, which the pin leaves off: `cargo tree -i x509-parser --target all -e all` prints nothing, so none of them is compiled.
`Cargo.lock` still holds exactly one `rustls`.
None of the MSRVs is above the workspace's 1.89, so `rust-version` stays 1.89.

Where each is used, with the features its manifest entry enables:

- `rustls`: the daemon, for the remote listener's `ServerConfig`, and the CLI, for the `ClientConfig` with the pinning verifier.
- `tokio-rustls`: the daemon's `TlsAcceptor` and the CLI's `TlsConnector`, with `default-features = false`.
- `rcgen`: the daemon, to generate its key pair and self-signed certificate (`src/tls_identity.rs`), and the CLI's tests, as a dev-dependency, to make a server with another certificate.
- `sha2`: the daemon, for the digests of enrollment tokens and device secrets and the certificate fingerprint, and the CLI, for the fingerprint of the certificate it is shown; with `default-features = false`, without `alloc` and `oid`.
- `subtle`: the daemon, for the comparison of digests, and the CLI, for the comparison of fingerprints.
- The CLI still does not depend on `noetaxis-daemon`; the payload grammar, the paths and the credential scheme it shares with the daemon are in `noetaxis_protocol::remote`, which depends on no TLS crate.

Each capability ADR 0025 relies on, with the evidence on each line.
Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`.
Test names are tests of `noetaxis-daemon`, run with `cargo test -p noetaxis-daemon`, unless they name `noetaxis-cli`, whose tests run with `cargo test --workspace`.

- `ServerConfig::builder_with_provider` (`rustls-0.23.49/src/server/server_conn.rs`, line 513) takes the `aws-lc-rs` provider, `with_safe_default_protocol_versions` (`src/builder.rs`, line 200) enables `DEFAULT_VERSIONS`, which is `ALL_VERSIONS`, TLS 1.3 and TLS 1.2 with the `tls12` feature (`src/versions.rs`, line 46), `with_no_client_auth` (`src/server/builder.rs`, line 32) asks for no client certificate, and `with_single_cert` (line 65) serves one certificate chain with its key.
  The daemon builds the remote listener's configuration so in `transport::server_config`; `a_device_enrolls_over_tls_and_then_lists_attaches_and_follows_as_itself` (`tests/remote.rs`) completes handshakes against it.
- A `ServerConfig` built this way has `max_early_data_size: 0` (`rustls-0.23.49/src/server/builder.rs`, line 121), so the server accepts no TLS 1.3 early data unless it sets the field, and the daemon does not; no test sends early data.
- `TlsAcceptor::accept` (`tokio-rustls-0.26.6/src/server.rs`, line 37) runs the server handshake over any stream, and its documentation recommends wrapping it in a timeout (line 32).
  The daemon runs each handshake in a task of its own under `tokio::time::timeout` with `HANDSHAKE_TIMEOUT`; `stalled_connections_that_never_start_tls_hold_back_no_other_client` and `plain_http_with_a_valid_credential_on_the_remote_port_gets_no_http_answer_and_changes_nothing` (`tests/remote.rs`) show stalled and plain-text connections hold back no other client and never reach a route.
- `ClientConfig::builder_with_provider(...).dangerous()` (`rustls-0.23.49/src/client/builder.rs`, line 85) and `with_custom_certificate_verifier` (line 107) replace the web PKI verifier with the CLI's `PinnedCertificate`, which delegates the handshake signatures to `verify_tls12_signature` and `verify_tls13_signature` (`src/webpki/verify.rs`, lines 155 and 192) with the provider's algorithms.
  `noetaxis-cli` `daemon_remote::tests::the_verifier_accepts_exactly_the_certificate_with_the_pinned_fingerprint`, `daemon_remote::tests::the_verifier_reports_the_providers_schemes`, and `noetaxis-cli` `tests/daemon_remote.rs` `a_server_with_another_certificate_sees_no_completed_handshake_and_no_request` and `a_credential_file_with_another_fingerprint_fails_before_any_request` exercise it.
- `KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)` (`rcgen-0.14.12/src/key_pair.rs`, line 96) generates the key, `CertificateParams::new` (`src/certificate.rs`, line 111) takes the subject alternative names, `self_signed` (line 154) signs the certificate with its own key, and `KeyPair::serialize_pem` (`src/key_pair.rs`, line 446) and `Certificate::pem` (`src/certificate.rs`, line 41) give their PEM; with `aws_lc_rs` and without `ring`, `src/ring_like.rs` (lines 1 to 4) takes its primitives from `aws-lc-rs`.
  `device_token_prints_one_payload_line_with_the_fingerprint_of_the_persisted_certificate`, `two_device_token_processes_on_a_fresh_state_directory_print_the_same_fingerprint` and `a_certificate_without_its_key_is_an_error_and_a_lone_key_is_replaced` (`tests/devices_admin.rs`) generate, persist and read back the identity.
- `Sha256` (`sha2-0.11.3/src/lib.rs`, line 36) implements `Digest`, whose `digest` (`digest-0.11.3/src/digest.rs`, line 56) hashes one input in a call.
  `device_auth::tests::the_hash_is_sha256_of_the_text` and `tls_identity::tests::the_fingerprint_is_sha256_in_lowercase_hex` check it against known digests.
- `subtle`'s `ConstantTimeEq for [T]` (`subtle-2.6.1/src/lib.rs`, line 289), whose reading the session protocol milestone above records, compares the 32-byte digests of tokens and secrets and the 32 bytes of a fingerprint.
  `device_auth::tests::only_the_stored_hash_matches` and `a_wrong_secret_and_an_unknown_or_malformed_id_are_refused_alike` (`tests/store_devices.rs`) exercise the store's comparison.
- `getrandom::fill`, whose reading the store milestone above records, draws the 32 bytes of each enrollment token and device secret; `device_auth::tests::random_hex_is_256_fresh_bits_in_lowercase_hex` exercises it.

Not added in this milestone, so this subsection records no version, license or MSRV for them:

- `ring`, as `rcgen`'s or `rustls`' provider: `aws-lc-rs` is already the provider of the PostgreSQL connector's TLS, and one provider keeps one set of primitives to audit.
- `rustls-webpki`'s client certificate verifier, for mutual TLS: ADR 0025 rejects mutual TLS for this milestone.
- `argon2`, `scrypt` and `bcrypt`, for the stored secrets: ADR 0025 explains why a password hash adds nothing for 256-bit random secrets.
- `rustls-pemfile`: `rustls::pki_types::pem::PemObject` reads the key and certificate files.

Sources:

11. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/{rustls-0.23.49,tokio-rustls-0.26.6,rcgen-0.14.12,sha2-0.11.3,aws-lc-rs-1.20.0,pem-4.0.1,yasna-0.6.0,time-0.3.55,deranged-0.5.9,num-conv-0.2.2,powerfmt-0.2.1,time-core-0.1.9,x509-parser-0.18.1}/Cargo.toml`, fields `license`, `rust-version` and `edition`, and the `[features]` table of `rcgen` (checked 2026-12-17)

### Phase 4 audit (2026-12-18)

The last Phase 4 milestone adds no dependency; it checks that this section has a complete row for every crate Phase 4 adds and a reason for every candidate it did not use.

Every crate that `git diff main -- Cargo.toml 'crates/*/Cargo.toml'` adds, as a new pin of the root `[workspace.dependencies]` or through a new feature of an existing pin, has a row with version, release date, license and MSRV above:

- `tokio-macros`, through the `macros` feature of `tokio`: the first table of this section.
- `getrandom`: the workspace store milestone, and again the session protocol milestone.
- `axum`, `hyper`, `hyper-util`, `http-body-util`, `subtle`, `tokio-tungstenite` and `futures-util`: the session protocol milestone.
- `tracing`, `tracing-subscriber` and `security-framework`: the source registry milestone.
- `arrow-ipc`: the query milestone.
- `tokio-rustls`, `rcgen` and `sha2`: the remote access milestone.

The other crates the new manifests name were pinned before Phase 4: `tokio`, `clap`, `rusqlite` and `rustls` have rows or notes in this section, and `serde`, `serde_json`, `thiserror` and `tokio-postgres` keep the pins of the earlier phases.
Each version in the rows is the one `Cargo.lock` resolves, and each license and MSRV matches the `license` and `rust-version` fields of the crate's `Cargo.toml` in the local registry.
The release dates of `tokio-macros` 2.7.2, `getrandom` 0.4.4 in the store milestone's table, `rustls` 0.23.49, `tokio-rustls` 0.26.6, `rcgen` 0.14.12 and `sha2` 0.11.3, earlier marked not verified, were read on this date from the `pubtime` field of Cargo's local copy of the crates.io index [12].
Every other release date in the rows agrees with that field.
The highest MSRV of a crate Phase 4 adds is 1.88 (`arrow-ipc`, `rcgen` and `sha2`), so `rust-version` stays 1.89: the root `Cargo.toml` still reads `rust-version = "1.89"`, and `git diff main -- Cargo.toml | grep rust-version` prints nothing.

Candidates the Phase 4 specification listed and Phase 4 does not use, beside those the milestones above already give a reason for (`uuid`, `keyring`, `signal-hook`, and the `ring` provider):

- `tower`: axum's router is already a Tower service, and the daemon serves it through `hyper-util`'s `TowerToHyperService` (`crates/noetaxis-daemon/src/transport.rs`), so it names no `tower` item; `tower` 0.5.3 comes in through `axum` only (`cargo tree -i tower`).
- `tower-http`: the only layer on the daemon's routes is its authentication, an axum `middleware::from_fn_with_state` (`crates/noetaxis-daemon/src/transport.rs`), and its log has a format of its own, so no `tower-http` layer is used.
- `tokio-tungstenite` and `tungstenite` 0.30.0, releases newer than the pin: axum 0.8.9's `ws` feature requires `tokio-tungstenite` 0.29.0 (`axum-0.8.9/Cargo.toml`, the `tokio-tungstenite` dependency), so the pin stays at 0.29.0 and `Cargo.lock` holds one `tokio-tungstenite`.
- `ulid`: an ID body is 26 characters of Crockford base32 over time and random bits that `crates/noetaxis-daemon/src/id.rs` encodes itself with `getrandom`, so `ulid` would add a package for the same reason as `uuid` (ADR 0018, "ID format").
- `base64`: no value the daemon or the client writes is base64; tokens, device secrets and certificate fingerprints are lowercase hexadecimal and IDs are Crockford base32, and the `base64` versions in `Cargo.lock` come in through `axum`, `arrow-cast`, `pem` and `postgres-protocol` only.
- `rustix` and `nix`: the daemon sets owner-only modes through `std::os::unix::fs`, takes its state directory lock with `std::fs::File::try_lock`, receives signals through Tokio's `signal` feature, and authenticates local clients with a token rather than peer credentials (ADR 0019); its tests send signals with the system's `kill`.
  Neither crate is in the normal build: `cargo tree -i rustix --target all -e normal` prints nothing, and `nix` is not in `Cargo.lock`.
- `tempfile`: the daemon's tests take their scratch paths under `CARGO_TARGET_TMPDIR` through `crates/noetaxis-daemon/tests/scratch_support/mod.rs`, the CLI's tests under `CARGO_TARGET_TMPDIR` too, and the artifact writer writes `<QUERY_ID>.arrow.tmp`, syncs it and renames it itself (ADR 0023); `tempfile` is not in `Cargo.lock`.

Sources:

12. `~/.cargo/registry/index/index.crates.io-1949cf8c6b5b557f/.cache/`, the entries of `tokio-macros`, `getrandom`, `rustls`, `tokio-rustls`, `rcgen` and `sha2` and of every other crate in the rows of this section, field `pubtime` of the locked version, the date crates.io published it (checked 2026-12-18)

## 13. Phase 5: PTY host and terminal emulation (2026-12-18)

The first Phase 5 milestone adds the module `terminal` of `noetaxis-daemon`, a PTY host and its libghostty-vt terminal; [ADR 0027](../decisions/0027-phase-5-crate-boundary.md) records where it lives, [ADR 0028](../decisions/0028-pty-host-and-terminal-emulation.md) how it works and why each crate below is used or rejected, and [ADR 0029](../decisions/0029-rust-version-1-96.md) the `rust-version` it raises.
Decision 9 below, libghostty-vt only, stands: the emulator is libghostty-vt, and the two bindings below are two ways to reach it.

| Candidate | Version | Released | License | MSRV | Used or rejected | Reason |
| --- | --- | --- | --- | --- | --- | --- |
| `ghostty-vt` (with `ghostty-vt-sys`) | 0.9.0+ghostty-vt.1.0.1 | 2026-11-14 [2] | Apache-2.0 [1] | 1.96 [1] | used, by the daemon only | Links the official libghostty-vt release vt-1.0.1, pinned with sha256 values: prebuilt on macOS with no Zig, built from the source tarball with Zig 0.17 on Linux; its `snapshot::encode` and `snapshot::Decoder` encode a terminal and rebuild a new one from the bytes alone. |
| `libghostty-vt` (with `libghostty-vt-sys`) | 0.2.2 | 2026-09-28 [2] | MIT OR Apache-2.0 [1] | 1.90 [1] | rejected | Clones a Ghostty commit with git at build time and builds it with Zig on every platform; that commit refuses Zig 0.17.1 and Zig 0.15.2's build runner did not link on macOS 26.7.1; its safe API has no snapshot, serialize or decode function. |
| `pty-process` (feature `async`) | 0.5.4 | 2026-10-19 [2] | MIT [1] | none published, edition 2024 [1] | used, by the daemon only | Opens a PTY, gives Tokio `AsyncRead` and `AsyncWrite` halves, resizes it, and spawns a `tokio::process::Child` as a session leader with the PTY as its controlling terminal, the `unsafe` `pre_exec` call staying inside the crate. It opens the controlling side without `O_CLOEXEC` and sets `FD_CLOEXEC` in a second call (`src/sys.rs`, lines 10 to 20), so the daemon serializes its spawns (ADR 0028). |
| `close_fds` | 0.3.2 | 2021-06-05 [2] | MIT [1] | none published, edition 2018 [1] | used, by the daemon only | Its safe `CloseFdsBuilder::cloexecfrom` marks every descriptor from a number up `FD_CLOEXEC` without closing any, so a descriptor the daemon inherited never reaches a terminal's or an agent's child; safe Rust and `rustix` cannot reach a descriptor the code does not own (ADR 0028). No release since 2021-06-05: the function used is short, and on Linux it is one `close_range` call with `CLOSE_RANGE_CLOEXEC`, so it is kept small enough to replace. |
| `portable-pty` | 0.9.0 | 2025-02-11 [2] | MIT [1] | none published [1] | rejected | Its reader and writer are blocking `std::io::Read` and `Write` trait objects, so each PTY would hold a thread under Tokio; no release since 2025-02-11 (section 9). |
| `rustix` (feature `process`) | 1.1.6 | 2026-10-27 [2] | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT [1] | 1.65 [1] | used for signals only | Its safe `kill_process` sends `SIGHUP`, `SIGINT` and `SIGTERM`, which Tokio's `Child` cannot; rejected for spawning, which would need the `unsafe` `pre_exec` in this repository to give the child its controlling terminal. |
| `nix` | 0.32.0 | 2026-11-14 [2] | MIT [1] | 1.69 [1] | rejected | `forkpty` is an `unsafe fn`, and `openpty` leaves the same `pre_exec` step to the caller. It is in `Cargo.lock` only through `zip`, a build dependency of `ghostty-vt-sys`, and no code of this repository names it. |
| `alacritty_terminal` | 0.26.0 | 2026-04-06 [2] | Apache-2.0 [1] | 1.85.0 [1] | not used: the recorded fallback only | A terminal emulator other than libghostty-vt, which decision 9 excludes; it is the emulator to propose to the user if libghostty-vt stops being usable, and no manifest of this repository depends on it. |
| `vte` | 0.15.0 | 2025-02-02 [2] | Apache-2.0 OR MIT [1] | 1.62.1 [1] | rejected | A VT parser that "doesn't assign meaning to the parsed data and is thus not itself sufficient for writing a terminal emulator" (`vte-0.15.0/src/lib.rs`, lines 3 to 5): no screen, cursor or scrollback, and no snapshot. |

`ghostty-vt` and `ghostty-vt-sys` publish `rust-version = "1.96"`, the highest MSRV of any package in `Cargo.lock`, so the workspace `rust-version` rises from 1.89 to 1.96 (ADR 0029).
The libghostty-vt library itself is MIT (section 10); the Rust binding over it is Apache-2.0.
The binding brings `dirs` 6.0.0 into the daemon's normal build, and with it `option-ext` 0.2.0, licensed MPL-2.0 [1], a file-level copyleft license like `uniffi`'s in section 9; it is used unmodified.
Its build script, which runs on the build host only, brings `ureq` 3.6.0 (rustls on Linux, `native-tls` on macOS and Windows), `zip` 9.10.0, `tar`, `flate2` and `sha2` 0.10.9, and `ureq` brings `webpki-root-certs` 1.0.12, licensed CDLA-Permissive-2.0 [1].
ADR 0029 lists the MSRV of every package this milestone adds to `Cargo.lock`; none is above 1.96.
This changes two facts the Phase 4 audit above records for its date: `rustix` is now in the daemon's normal build, and `nix` is now in `Cargo.lock`, as a build dependency of a build dependency.

### Verified in this repository (2026-12-18)

Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`.
Test names are tests of `noetaxis-daemon`, run with `cargo test -p noetaxis-daemon --test terminal --test terminal_leaks`.

- `ghostty-vt-sys` pins libghostty-vt vt-1.0.1, commit `108cacb17ed8990840cd14abfce43d8ed8503ca1`, with the sha256 of the source tarball, the Zig package tarball, the XCFramework and the Windows archives (`ghostty-vt-sys-0.9.0+ghostty-vt.1.0.1/GHOSTTY.lock`); it links the prebuilt library on macOS, iOS and Windows GNU and builds from source with `zig build --system` elsewhere (`README.md`, lines 13 to 27; `build.rs`, lines 1 to 33), and refuses any Zig but 0.17.x (`build.rs`, lines 968 and 1006 to 1014).
  On macOS the default build linked the prebuilt library without Zig, and `GHOSTTY_VT_FROM_SOURCE=1` with Zig 0.17.1 built it from source; in a native `linux/arm64` container the source build succeeded and both test files passed.
- `snapshot::encode` (`ghostty-vt-0.9.0+ghostty-vt.1.0.1/src/snapshot.rs`, line 37) and `Decoder::new` with `decode` (lines 147 and 208) encode a terminal and rebuild a new one from the bytes alone; `snapshot_after_the_first_reader_left_restores_the_alternate_screen_cell_for_cell` restores an alternate-screen program's screen, every cell and the cursor, from the bytes of a snapshot taken after its first reader was dropped.
- Encoding a terminal stopped inside an escape sequence needs continuation tracking (`src/snapshot.rs`, lines 7 to 9; `Terminal::set_continuation_max_bytes`, `src/terminal.rs`, line 803); `snapshot_while_the_output_stops_inside_an_escape_sequence` shows it encodes and restores with tracking on.
- Every handle of `ghostty-vt` is neither `Send` nor `Sync` (`src/lib.rs`, lines 27 to 29), so the daemon keeps each terminal on a thread of its own (`crates/noetaxis-daemon/src/terminal/emulator.rs`).
- `libghostty-vt-sys` 0.2.2 clones Ghostty at build time (`libghostty-vt-sys-0.2.2/build.rs`, lines 6, 7 and 357 to 394) and runs `zig build` (line 144); its build failed here with Zig 0.17.1 ("Your Zig version v0.17.1 does not meet the required build version of v0.15.2") and with Zig 0.15.2 (undefined libc symbols when linking Zig's build runner), and `libghostty-vt-0.2.2/src/` has no snapshot function (`src/screen.rs`, line 193, `TrackedGridRef::snapshot`, converts a grid reference).
- `pty-process` spawns the child as a session leader with its controlling terminal (`pty-process-0.5.4/src/command.rs`, lines 178 to 192; `src/sys.rs`, lines 149 to 155) and gives async halves that resize (`src/pty.rs`, lines 62, 231, 250 and 255); `spawn_and_read_the_childs_output`, `write_reaches_the_child_which_echoes_it` and `resize_sends_sigwinch_and_the_child_reports_the_new_size`, where the child's own `WINCH` trap reports the new size, exercise it.
- `rustix::process::kill_process` is safe (`rustix-1.1.6/src/process/kill.rs`, line 16); `signal_ends_the_child_with_a_signal_exit_status` ends a child with `SIGTERM` through it and reads the signal from its exit status, and `a_child_that_exits_on_its_own_is_reaped_with_its_exit_code` reads an exit code.
- `no_zombie_and_no_descriptor_after_the_child_exited_and_was_reaped`, `no_zombie_and_no_descriptor_after_shutdown_while_the_child_ran` and `no_zombie_and_no_descriptor_after_drop_while_the_child_ran` check, one case each, that no process with the child's ID remains, running or defunct, and that the count of `/dev/fd` entries returns to its value from before the PTY was opened.
- `close_fds::CloseFdsBuilder::cloexecfrom` is safe (`close_fds-0.3.2/src/closefds/mod.rs`, line 87), unlike its `closefrom` (line 118), and on Linux calls `close_range` with `CLOSE_RANGE_CLOEXEC` (`src/closefds/cloexec.rs`, lines 10 to 27); `a_descriptor_inherited_without_close_on_exec_does_not_reach_a_pty_child` (`tests/terminal_leaks.rs`) gives the test process a descriptor without `FD_CLOEXEC` and finds that the PTY child does not keep it (added 2026-12-19, after CI run 50431577897 found the gap).
- `portable-pty-0.9.0/src/lib.rs`, lines 97, 102 and 138: the blocking reader, writer and `wait`.
- `nix-0.32.0/src/pty.rs`, lines 256 and 351: `openpty` and the `unsafe fn forkpty`.
- `vte-0.15.0/src/lib.rs`, lines 1 to 8: a parser that is not by itself a terminal emulator.

Sources:

1. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/{ghostty-vt-0.9.0+ghostty-vt.1.0.1,ghostty-vt-sys-0.9.0+ghostty-vt.1.0.1,libghostty-vt-0.2.2,libghostty-vt-sys-0.2.2,pty-process-0.5.4,close_fds-0.3.2,portable-pty-0.9.0,rustix-1.1.6,nix-0.32.0,alacritty_terminal-0.26.0,vte-0.15.0}/Cargo.toml`, fields `license`, `rust-version` and `edition`, and `cargo metadata --format-version 1 --locked` for `option-ext` 0.2.0 and `webpki-root-certs` 1.0.12 (checked 2026-12-18)
2. `~/.cargo/registry/index/index.crates.io-1949cf8c6b5b557f/.cache/`, the entry of each candidate, field `pubtime` of the version in the row (checked 2026-12-18)

## 14. Phase 5: MCP server (2026-12-18)

The MCP milestone adds `noetaxis mcp`, a stdio MCP server in the module `mcp` of `noetaxis-cli` that reaches the daemon only through `noetaxis-protocol` and the CLI's client; [ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md) records its placement, transport and SDK, [ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md) the identity of a connection, and [ADR 0033](../decisions/0033-mcp-read-tools-and-output-bounds.md) its tools and bounds.
Section 7 above is the survey of `rmcp` made before; this section records the version pinned and what was verified of it.

| Candidate | Version | Released | License | MSRV | Used or rejected | Reason |
| --- | --- | --- | --- | --- | --- | --- |
| `rmcp`, features `server` and `transport-io` | 3.16.0, pinned `~3.16` with `default-features = false` | 2026-12-17 [2] | Apache-2.0 [1] | 1.88 [1] | used, by the CLI only | The official Rust SDK of MCP (section 7): its `ServerHandler`, its stdio transport and its JSON-RPC framing and version negotiation. |
| `rmcp`, feature `client` | 3.16.0 | 2026-12-17 [2] | Apache-2.0 [1] | 1.88 [1] | used, as a dev-dependency of the CLI only | The scripted client of the MCP tests, over the stdin and stdout of the `noetaxis mcp` child. |
| `rmcp`, feature `macros` (`rmcp-macros`) | 3.16.0 | 2026-12-17 [2] | Apache-2.0 [1] | 1.88 [1] | not used | The handler is written by hand, so each input schema is written out as documented and no proc-macro crate is compiled (ADR 0031). |
| `rmcp`, feature `transport-child-process` (`process-wrap`) | 3.16.0 | 2026-12-17 [2] | Apache-2.0 [1] | 1.88 [1] | not used | Its child is killed on drop from a spawned Tokio task; the tests own the child with `std::process` instead (ADR 0031). |
| `rmcp`, feature `transport-streamable-http-server` | 3.16.0 | 2026-12-17 [2] | Apache-2.0 [1] | 1.88 [1] | not used | Streamable HTTP is decided against for now (ADR 0031). |
| `schemars` (with `schemars_derive`) | 1.2.3 | 2026-10-12 [2] | MIT [1] | 1.74 [1] | in the CLI's build through rmcp's `server` feature | rmcp's `server` feature requires it (`Cargo.toml`, line 130); no code of this repository names it. |
| `jsonschema`, `default-features = false` | 0.65.0 | 2026-12-07 [2] | MIT [1] | 1.85.0 [1] | used, as a dev-dependency of the CLI only | Validates every tool's input schema as a JSON Schema in the MCP tests; without its default features `resolve-http`, `resolve-file`, `tls-aws-lc-rs` and `idna`, so it compiles no HTTP client and no TLS (its `Cargo.toml`, `[features]`). |

The highest MSRV of the packages the milestone adds to `Cargo.lock` is `uuid` 1.29.3's 1.89.0 [1], under the workspace `rust-version` of 1.96, which stays ([ADR 0029](../decisions/0029-rust-version-1-96.md)).
`Cargo.lock` holds one version of `rmcp`.
In the CLI's normal build rmcp brings `schemars`, `schemars_derive`, `serde_derive_internals`, `dyn-clone`, `ref-cast`, `ref-cast-impl`, `jiff`, `jiff-core`, `jiff-static`, `pastey`, `uuid`, `futures`, `futures-executor`, `futures-io`, `futures-macro`, `portable-atomic`, `portable-atomic-util`, `strum` 0.28, `strum_macros` 0.28, `unicode-general-category`, `foldhash` 0.2 and `tracing-attributes`, each licensed MIT, Apache-2.0, MIT OR Apache-2.0, Unlicense OR MIT (`jiff`) or Zlib (`foldhash`) [1].
rmcp depends on `tracing` with its default features (`Cargo.toml`, line 1096), so a workspace build compiles `tracing` with its `attributes` feature, and `tracing-attributes` with it, for the daemon too; `cargo tree -p noetaxis-daemon -i tracing-attributes` finds no path, so the daemon's own build keeps the `std` feature only.
`jsonschema` brings dev-only dependencies, among them `referencing`, `fancy-regex`, `fluent-uri`, `email_address`, `bytecount`, `micromap`, `uuid-simd` and `borrow-or-share`, licensed MIT, MIT OR Apache-2.0 or MIT-0 [1].

### Verified in this repository (2026-12-18)

Crate source paths are relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/rmcp-3.16.0/`.
Test names are tests of `noetaxis-cli`: the unit tests of `src/mcp/`, run with `cargo test --workspace --bin noetaxis -- mcp::`, and `tests/daemon_mcp.rs` and `tests/mcp_boundary.rs`, run with `cargo build --workspace` then `cargo test --workspace --test daemon_mcp --test mcp_boundary`.

- Features (`Cargo.toml`): `default` is `base64`, `chrono`, `macros`, `server` and `skill-digest` (line 98), so the pin turns default features off; `server` is `transport-async-rw`, `schemars`, `pastey` and `uuid` (line 130); `transport-io` adds Tokio's `io-std` and `net` (line 169); `transport-async-rw` Tokio's `io-util` and `tokio-util`'s `codec` (line 159); `client` is `serde_path_to_error` and `tokio-stream` (line 88); `transport-child-process` adds Tokio's `process` and `process-wrap` (line 163); `transport-streamable-http-server` is a feature of its own (line 192); `rust-version` is 1.88 (line 14) and `license` Apache-2.0 (line 28).
- `transport::stdio()` is Tokio's stdin and stdout (`src/transport/io.rs`, line 20), and a pending read of that stdin cannot be cancelled (lines 17 to 19), so `noetaxis mcp` shuts its runtime down without waiting for it; `the_server_completes_the_handshake_lists_its_tools_and_answers_every_tool` shows the server answering over its pipes and exiting with status 0 once its stdin closes, with every stdout line a JSON-RPC message.
- A pair of an `AsyncRead` and an `AsyncWrite` is a transport (`src/transport/async_rw.rs`, line 27); the tests give rmcp's client the child's stdout and stdin as that pair (`tests/mcp_support/mod.rs`).
- `serve_server` (`src/service/server.rs`, line 462) serves a `ServerHandler`; a `tools/call` request reaches its `call_tool` (`src/handler/server.rs`, line 302), whose documentation separates a tool error, `CallToolResult` with `isError: true`, from a JSON-RPC error (lines 631 to 658); the default `list_prompts` and `list_resources` answer method not found without the capability (lines 538 to 559).
  `daemon_errors_are_tool_errors_and_a_later_call_succeeds` shows a refused call arriving as a tool error at the client and an unknown tool as a JSON-RPC error with code `-32602`.
- `CallToolResult::structured` and `structured_error` set the value as structured content and its compact JSON text as the one text content, with `isError` false or true (`src/model.rs`, lines 4429 and 4456); `the_result_is_a_tool_error_with_one_error_object` and the tests' `success` and `failure` helpers check both forms.
- The protocol revisions: `2024-11-05` to `2026-07-28` (`src/model.rs`, lines 169 to 173), every one of them supported by default (lines 204 to 210; `src/handler/server.rs`, lines 500 to 502), `2025-11-25` the newest with an `initialize` handshake (`src/model.rs`, line 201); the handshake of the tests negotiates `2025-11-25`.
- The `initialize` handler keeps the client's `clientInfo` as the peer's information (`src/handler/server.rs`, line 434), which `noetaxis mcp` never reads (ADR 0032).
- `TokioChildProcess` kills its child on drop from a task it spawns (`src/transport/child_process.rs`, lines 68 to 78) and puts it in a new process group (line 302); not used (ADR 0031).
- `jsonschema` 0.65.0: `validator_for` and `meta::is_valid` (`jsonschema-0.65.0/src/lib.rs`, lines 1466 and 2203) check each declared input schema in `the_server_completes_the_handshake_lists_its_tools_and_answers_every_tool`.
- The dependency boundary: `the_cli_reaches_rmcp_and_never_the_daemon` and `the_core_and_the_protocol_crate_never_reach_rmcp` in `tests/mcp_boundary.rs`, on the graph of `cargo metadata --locked`.

Sources:

1. `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/{rmcp-3.16.0,schemars-1.2.3,jsonschema-0.65.0}/Cargo.toml`, fields `license` and `rust-version`, and `cargo metadata --format-version 1 --locked` for the `license` and `rust_version` of every other package named here (checked 2026-12-18)
2. `~/.cargo/registry/index/index.crates.io-1949cf8c6b5b557f/.cache/`, the entries of `rmcp`, `schemars` and `jsonschema`, field `pubtime` of the version in the row (checked 2026-12-18)

## 15. Phase 5: Claude Code (2026-12-19)

The Claude Code adapter milestone adds the daemon's module `agent`, which runs the installed Claude Code headless for Agent blocks; [ADR 0041](../decisions/0041-claude-code-adapter.md) records the interface, every flag with its source and the permission mechanism.
Claude Code is not a dependency of any crate: it is an executable the user installs and logs in to, which the daemon runs as a child process and the tests replace with a fake.
The milestone adds no crate and changes no version in `Cargo.lock`; the fake, `crates/noetaxis-daemon/examples/fake_claude.rs`, uses only the standard library and `serde_json`, already a dependency of the daemon.

| Candidate | Version | Used or rejected | Reason |
| --- | --- | --- | --- |
| Claude Code, `claude -p` with stream-json input and output | 2.1.353 [1] | used, as a child process of the daemon | One JSON object per line in both directions, the session ID in its output, `--resume` to continue a session, `--mcp-config` with `--strict-mcp-config` for a run-local MCP server, and `--permission-prompt-tool` to route permission prompts to an MCP tool [1] [2]. |
| Claude Code interactive, in a Terminal block | 2.1.353 | rejected for Agent blocks | Its output is a rendered screen, not structure, and terminal output never becomes a structured result ([ADR 0040](../decisions/0040-persistent-terminal-blocks.md)). |
| The Claude Agent SDK | not evaluated further | rejected | A TypeScript or Python library: a second runtime for a Rust daemon. |

### Verified in this repository (2026-12-19)

- `claude --version` printed `2.1.353 (Claude Code)`, and `claude --help` lists `-p, --print`, `--input-format` with `stream-json`, `--output-format` with `stream-json`, `--verbose`, `--mcp-config`, `--strict-mcp-config`, `--permission-mode` with `manual` among its choices and `-r, --resume`, quoted in ADR 0041; `--permission-prompt-tool` has no entry of its own and is named only in the help of `--permission-prompts`.
- `claude -p --input-format stream-json --output-format stream-json`, run without `--verbose` in a scratch directory, exited 1 with `Error: When using --print, --output-format=stream-json requires --verbose`.
- One turn run through the adapter of `noetaxisd` on 2026-12-18 wrote the six stream-json lines of `crates/noetaxis-daemon/tests/fixtures/claude-code/transcript.jsonl`, whose README records the command line and the scrub; its `init` line named the MCP server of the run-local configuration as `connected`, and its `tool_result_meta` showed the Bash call accepted by the user's own settings without a permission prompt.
- Tokio's `Command::process_group` (`tokio-1.54.2/src/process/mod.rs`, line 790) starts each turn's process as the leader of a new group, and rustix's safe `kill_process_group` (`rustix-1.1.6/src/process/kill.rs`, line 35) stops the group, both through features the daemon already enables.

Sources:

1. `claude --version` and `claude --help` of Claude Code 2.1.353, run on 2026-12-19
2. https://code.claude.com/docs/en/cli-reference, https://code.claude.com/docs/en/headless, https://code.claude.com/docs/en/errors and https://code.claude.com/docs/en/env-vars (read 2026-12-19)

## Arrow version compatibility

Latest release of each crate and the arrow-rs major it depends on:

| Crate (latest release) | Arrow requirement | Arrow major(s) accepted | Source |
| --- | --- | --- | --- |
| `arrow` 60.2.0 | n/a | 60 | [1] |
| `duckdb` 1.20001.0 | `arrow ^60` | 60 | [2] |
| `adbc_core` 0.25.0 | `arrow-array`, `arrow-schema` `>=58, <61` | 58, 59, 60 | [3] |
| `adbc_driver_manager` 0.25.0 | `>=58, <61` | 58, 59, 60 | [3] |
| `adbc_ffi` 0.25.0 | `>=58, <61` | 58, 59, 60 | [3] |
| `datafusion` 56.0.0 | `arrow ^60.1.0` | 60 (>= 60.1) | [4] |
| `datafusion-table-providers` 0.16.0 | `arrow ^60.1`; also `duckdb >=1.20000.1, <1.20100.0`, `adbc_core ^0.25` | 60 | [5] |
| `datafusion-table-providers-postgres` 0.16.0 | `arrow ^60.1` | 60 | [5] |
| `adbc_datafusion` 0.23.0 | `^58.1.0` | 58 | [3] |
| `adbc_snowflake` 0.23.0 | `>=53.1.0, <59` | 53 to 58 | [3] |
| `adbc_clickhouse` 0.1.2 | `^58.3` / `^58.4.1` | 58 | [5] |
| `pgpq` 0.12.0 | `arrow-array ^59` | 59 | [5] |
| `connectorx` 0.4.6 | `arrow ^56` (optional) | 56 | [5] |
| `rusqlite`, `tokio-postgres`, `sqlx` | none | n/a | [5] |

Do duckdb, ADBC and DataFusion agree today?
Yes.
`duckdb` 1.20001.0 (`^60`), `adbc_core`/`adbc_driver_manager`/`adbc_ffi` 0.25.0 (`>=58, <61`) and `datafusion` 56.0.0 (`^60.1.0`) can all resolve to a single `arrow` 60.2.0.
`datafusion-table-providers` 0.16.0 is an existing published crate that depends on all three at once on arrow 60, which is evidence the combination resolves [5].

Has it always been that way?
No, and the history shows the agreement is temporary:

- duckdb 1.10505.0 and 1.10506.0 (up to 2026-09-30) required `arrow ^58`, then 1.20000.0 (2026-10-22) jumped to `^60`, skipping 59 entirely [2].
- DataFusion 55.0.0 to 55.3.0 (2026-08-18 to 2026-11-17) required `arrow ^59.2.0` [4].
- So from 2026-08-18 to 2026-10-22, the latest duckdb (arrow 58) and the latest DataFusion (arrow 59) could not share RecordBatch types.
- `adbc_core` 0.24.0 accepted `>=58, <60`, and 0.25.0 widened to `<61` [3]; the wide range makes ADBC the least likely of the three to block an upgrade.

What it means for pinning in one Cargo workspace:

- Cargo unifies semver-compatible requirements, so declaring `arrow-*` 60 once in `[workspace.dependencies]` gives one arrow copy today.
- When requirements land on different majors (as in Aug to Oct 2026), Cargo builds both majors side by side.
  The build succeeds, but `arrow_array::RecordBatch` from arrow 58 and from arrow 60 are distinct Rust types and will not typecheck against each other.
- Crossing majors then requires a conversion at the boundary:
  - Arrow C Data / C Stream Interface: export with one major's `ffi` / `ffi_stream`, import with the other's.
    The C ABI is frozen by the Arrow spec [6], and the transfer is zero-copy.
    It is `unsafe` code, and arrow 60 made FFI struct fields private and `FFI_ArrowSchema::with_metadata` unsafe [7].
  - Arrow IPC: serialize with one major's `arrow-ipc`, read with the other's.
    Safe code, but it copies data.
- Practical rule: the workspace arrow major is set by the slowest of `duckdb` and `datafusion` that the workspace actually links.
  An upgrade of either may have to wait for the other.

Sources:

1. https://crates.io/api/v1/crates/arrow (checked 2026-12-15)
2. https://crates.io/api/v1/crates/duckdb/{1.10505.0,1.10506.0,1.20000.0,1.20000.1,1.20001.0}/dependencies (checked 2026-12-15)
3. https://crates.io/api/v1/crates/{adbc_core,adbc_driver_manager,adbc_ffi}/0.25.0/dependencies, https://crates.io/api/v1/crates/adbc_core/0.24.0/dependencies, https://crates.io/api/v1/crates/{adbc_datafusion,adbc_snowflake}/0.23.0/dependencies (checked 2026-12-15)
4. https://crates.io/api/v1/crates/datafusion/{55.0.0,55.3.0,56.0.0}/dependencies (checked 2026-12-15)
5. https://crates.io/api/v1/crates/{datafusion-table-providers,datafusion-table-providers-postgres}/0.16.0/dependencies, https://crates.io/api/v1/crates/adbc_clickhouse/0.1.2/dependencies, https://crates.io/api/v1/crates/pgpq/0.12.0/dependencies, https://crates.io/api/v1/crates/connectorx/0.4.6/dependencies, https://crates.io/api/v1/crates/rusqlite/0.44.0/dependencies (checked 2026-12-15)
6. https://arrow.apache.org/docs/format/CDataInterface.html (checked 2026-12-15)
7. https://api.github.com/repos/apache/arrow-rs/releases (60.0.0 notes; checked 2026-12-15)

## Implications for Phase 1 and 2

These are recommendations for the ADRs, each tied to the evidence above.

1. **SQLite crate: `rusqlite` with `bundled`.**
   It has an explicit `SQLITE_OPEN_READ_ONLY` flag, `Statement::readonly()` as a second guard, and a cross-thread `InterruptHandle` for cancellation (section 4).
   `bundled` pins SQLite 3.55.0 instead of depending on the host's version (section 4).
   Do not add `sqlx` with SQLite to the same workspace: `sqlx-sqlite` 0.9.1 and `rusqlite` 0.44.0 require incompatible `libsqlite3-sys` versions and only one can link (section 4).
   Open with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI | SQLITE_OPEN_NO_MUTEX`, since the default flags include `READ_WRITE | CREATE` (section 4).

2. **`noetaxis-core` should depend on `arrow-array` and `arrow-schema`, not on `arrow`.**
   The connector trait, capability report and bounded RecordBatch stream need `RecordBatch`, `SchemaRef` and `RecordBatchReader`, all in `arrow-array`/`arrow-schema` (section 1).
   The `arrow` facade adds compute crates (`arrow-cast`, `arrow-arith`, `arrow-string`, ...) the core does not need (section 1).
   Declare the arrow major once in `[workspace.dependencies]` so every crate moves together.
   Add `arrow-ipc` only where IPC is actually produced (daemon protocol, artifacts), and enable the `ffi` feature of `arrow-array` only where a C boundary exists.
   This does not prevent DuckDB in Phase 2 from pulling the full `arrow` crate into the graph (`duckdb` depends on `arrow ^60` with `ffi` and `prettyprint`) (section 2); the point is to keep the core's public API narrow, not to avoid the compile.

3. **Arrow major: start on 60.**
   It is the only major that the latest `duckdb`, `adbc_*` 0.25 and `datafusion` 56 all accept (Arrow version compatibility).
   Expect an arrow major roughly every quarter and treat each upgrade as an API change, since 60.0.0 changed schema metadata and FFI types (section 1).
   Keep connector code from exposing arrow types that are not re-exported through `noetaxis-core`, so an upgrade touches one place.

4. **ADBC: later, not in Phase 1.**
   The drivers that matter (PostgreSQL, SQLite) are C/C++ shared libraries with no crates.io packaging; prebuilt binaries cover macOS arm64 and Linux but not macOS x86_64 or iOS; and distribution goes through a third-party registry (section 3).
   That is a packaging and signing burden that does not pay off for a single SQLite connector.
   Keep the door open: shape the connector trait so an ADBC-backed connector can implement it (Arrow C Stream in, `RecordBatch` stream out), and revisit when a warehouse connector (Snowflake, BigQuery, Databricks) is needed, where ADBC is the only maintained Arrow-native route found (section 3).

5. **PostgreSQL in Phase 2: `tokio-postgres`.**
   It has an explicit `CancelToken`, binary result format on the extended-query path, streaming `RowStream`, and binary `COPY` support (section 5).
   sqlx's server-side cancellation is not verified, and its MSRV is 1.94.0 (section 5).
   There is no maintained, standalone, arrow-60 Postgres-to-Arrow reader crate: `connectorx` is on arrow 56, `pgpq` writes rather than reads, and `datafusion-table-providers-postgres` requires DataFusion (section 5).
   Plan to write the row-to-RecordBatch conversion in the connector, or accept the ADBC C++ driver and its packaging cost.
   The connector was built on `tokio-postgres` 0.7.19 with TLS from `tokio-postgres-rustls` and rustls on `aws-lc-rs`, writing the conversion itself for plain types first (section 5, [ADR 0009](../decisions/0009-postgresql-connector.md)).

6. **DuckDB in Phase 2: `duckdb` with a tilde pin, decide `bundled` per artifact.**
   Use `~1.20001` so a patch release cannot silently change the embedded DuckDB (section 2).
   Use `stream_arrow` for bounded streaming; it now returns per-batch `Result` rather than panicking (section 2).
   Give each worker its own connection via `try_clone()` because `Connection` is `!Sync`, and wire `interrupt_handle()` into the same cancellation path as SQLite (section 2).
   The default build downloads a prebuilt shared library at build time; `bundled` compiles DuckDB from source (section 2).
   `bundled` was measured on 2026-12-15 and chosen for the core's `duckdb` feature: on a cold target directory the CI job's clippy and test steps for that feature took 3 min 59 s to 4 min 38 s together on a 10-core Apple M5, compiling the C++ once per step (section 2, [ADR 0007](../decisions/0007-embedded-duckdb.md)).

7. **DataFusion: not in Phase 1 or 2.**
   Its MSRV (1.95.0) is above the local toolchain (1.94.1), it ties the workspace to its arrow major, and it ships a new major every two to three months (section 8).

8. **MCP: `rmcp` when the Rust MCP server is built.**
   It is the Tier 1 official SDK, supports stdio and Streamable HTTP, and targets the 2026-07-28 spec (section 7).
   Pin a minor version; releases are roughly weekly (section 7).

9. **Terminal integration: libghostty-vt only.**
   It is the only Ghostty surface with a stated stable C ABI, and it is tested on macOS and iOS (section 10).
   Do not build on `ghostty.h`; its own header says it is for the macOS app only (section 10).
   Rex is a reference for the daemon and session model, not a dependency, and its license is not verified (section 11).
