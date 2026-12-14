# ADR 0004: Connector strategy, with ADBC deferred

Status: Accepted (2026-12-15)

## Context

The master prompt sets the connectivity strategy as "ADBC-first where practical", native drivers where they provide better capabilities, and Arrow as the preferred result representation, and it asks that driver availability, maturity, packaging, platforms and licensing be evaluated before choosing.
Phase 1 of `ROADMAP.md` needs exactly one real connector, SQLite and read-only, to prove the connector interface without mocks.
The TypeScript oracle reaches SQLite, Postgres and MySQL through DuckDB `ATTACH ... (READ_ONLY)`, and only the SQLite path is attached by a test ([audit.md](../migration/audit.md) section 7 and section 2.4).
The ADBC-first option was evaluated against current upstream sources in [technology-evaluation.md](../architecture/technology-evaluation.md) section 3, and the SQLite crates in section 4.

What the evaluation found about ADBC for a Rust binary:

- The Rust crates (`adbc_core`, `adbc_driver_manager`, `adbc_ffi`, all 0.25.0, Apache-2.0) are an abstract API, a driver manager and a driver exporter; the only driver in the Rust tree is a dummy.
- The PostgreSQL and SQLite drivers that matter for Phases 1 and 2 are C/C++ shared libraries, and no crate on crates.io packages them for Rust.
- Prebuilt drivers come from a registry hosted by Columnar for Windows (amd64), macOS (arm64) and Linux (amd64 and arm64), with no macOS x86_64 and no iOS builds, and that registry is maintained independently of the Apache Arrow project.
- Loading a separately downloaded driver library inside an iOS app is not verified, and no iOS builds exist to try.
- The `adbc_core` 0.25.0 arrow range `>=58, <61` overlaps arrow 60 today, so the type-level coupling is not the obstacle.

What the evaluation found about SQLite crates:

- `rusqlite` 0.44.0 (MIT, MSRV 1.89.0) has an explicit `SQLITE_OPEN_READ_ONLY` flag, `Statement::readonly()`, and a cross-thread `InterruptHandle`; its `bundled` feature compiles SQLite 3.55.0 from C source.
- Its default open flags are `READ_WRITE | CREATE | URI | NO_MUTEX`, so read-only must be requested explicitly.
- `sqlx` 0.9.1 has `read_only` and `immutable` options for SQLite, but `sqlx-sqlite` 0.9.1 requires `libsqlite3-sys >=0.30.1, <0.41.0` while `rusqlite` 0.44.0 requires `^0.41.0`, and `libsqlite3-sys` declares `links = "sqlite3"`, so the two latest releases cannot share a workspace build.
- Interrupt and cancel support for SQLite in sqlx is not verified.

## Alternatives

### ADBC-first, starting with the ADBC SQLite driver

The connector layer would be the ADBC driver manager, and SQLite would be reached through the ASF C/C++ driver.
Every query would cross the Arrow C Stream Interface, which is zero-copy by design, and the result would already be Arrow.
The cost is a second native artifact per database per platform, a signing and notarization step for each on macOS, a driver discovery mechanism, and a dependency on a third-party registry or on building the C/C++ drivers from source (section 3).
For a single SQLite connector that burden does not pay off.

### `sqlx` for SQLite

`sqlx` would put SQLite and, in Phase 2, PostgreSQL under one crate family, since the evaluation lists `sqlx` 0.9.1 for both (section 4 and section 5).
Its SQLite cancellation is not verified, its MSRV is 1.94.0 (section 4), and its `libsqlite3-sys` range excludes the one `rusqlite` 0.44.0 needs, so choosing it would rule out `rusqlite` anywhere in the workspace, including the metadata store of ADR 0005.

### Reuse DuckDB `ATTACH`, as the TypeScript oracle does

The Rust CLI would embed DuckDB and attach SQLite through it.
This makes DuckDB a gateway for a single-source query, which `ROADMAP.md` ("Use DuckDB, but not as a gateway") and the master prompt's database-agnostic principle rule out, and it would not prove a native connector interface.

### `rusqlite` against the system SQLite

`rusqlite` without `bundled` would link the host's SQLite, which must be at least 3.45.3 (section 4).
The SQLite version, and so the behavior, would then vary by host.

### A native `rusqlite` connector with `bundled`, behind an ADBC-compatible trait

This is the chosen option.

## Choice

ADBC is deferred: it is not used in Phase 1.
The connector trait will be shaped so that an ADBC-backed connector can implement it later without changing callers: a connector takes a query, reports its capabilities explicitly, and returns a bounded `RecordBatch` stream (ADR 0003), which is the shape an ADBC connector produces when it imports an Arrow C Stream and yields `RecordBatch` values.
ADBC will be revisited when a warehouse connector (Snowflake, BigQuery or Databricks) is needed, where the evaluation found ADBC to be the only maintained Arrow-native route.

The Phase 1 connector is SQLite through `rusqlite` 0.44 with the `bundled` feature, which pins SQLite 3.55.0 instead of depending on the host's SQLite.
It will open databases with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI | SQLITE_OPEN_NO_MUTEX`, never with the default flags.
It will check `Statement::readonly()` before executing any statement, as a second guard that refuses writes even if the open flags were wrong.
It will cancel running queries through the connection's `InterruptHandle`, called from another thread.
It will build `RecordBatch` values from rows itself, since `rusqlite` has no Arrow output.
Because `rusqlite`'s `Connection` is `Send` and `!Sync`, each connection will be owned by one worker at a time.

`sqlx` with SQLite will not be added to the workspace: `sqlx-sqlite` 0.9.1 and `rusqlite` 0.44.0 require incompatible `libsqlite3-sys` versions, and the `links = "sqlite3"` declaration lets only one be linked.

## Trade-offs

The native connector means writing the row-to-`RecordBatch` conversion that an ADBC driver would have provided.
Deferring ADBC means the first warehouse connector will carry the packaging work that was avoided now.
`bundled` adds a C compile of SQLite to every clean build, in exchange for one known SQLite version on every host.
Choosing `rusqlite` fixes the workspace on its `libsqlite3-sys` line: any other crate that pins `libsqlite3-sys`, for example `connectorx` 0.4.6 through `rusqlite ^0.37` (section 4), cannot join the workspace while its range differs.
`rusqlite` is synchronous, so the connector will run its blocking calls off any async runtime's worker threads, as the master prompt requires for blocking native libraries.

## Limitations

iOS builds of `rusqlite` with `bundled` are not verified.
ADBC driver loading on iOS is not verified, and there are no iOS ADBC builds to try.
Cancellation of SQLite queries in `sqlx` is not verified; it plays no part in this choice beyond being an unknown.
The ADBC compatibility of the connector trait is a design property, not a tested one, until an ADBC-backed connector exists.
Phase 2 will add PostgreSQL and DuckDB connectors, whose own crate choices are separate decisions; the evaluation's recommendations for them (section 5 and section 2) are inputs, not decided here.

## Reversibility

Adding an ADBC-backed connector later is additive: it implements the same trait beside the SQLite connector, behind its own feature.
Replacing `rusqlite` with another SQLite crate is contained within the `sqlite` feature of `noetaxis-core` (ADR 0002), but it would also move the `libsqlite3-sys` line for the metadata store of ADR 0005.
Switching from `bundled` to the system SQLite is a feature change, at the cost of host-dependent SQLite versions.
Making ADBC the primary connector mechanism would be a larger change, mostly in packaging and distribution rather than in the trait.

## Evidence

- [technology-evaluation.md](../architecture/technology-evaluation.md) section 3 "Apache ADBC for Rust": the ADBC crate versions and arrow range, the C/C++ PostgreSQL and SQLite drivers, no crates.io packaging, the registry's platforms without macOS x86_64 or iOS, the third-party registry, iOS loading not verified, and the packaging cost.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 4 "SQLite: rusqlite vs sqlx": `rusqlite` 0.44.0 version, license and MSRV, bundled SQLite 3.55.0, the minimum system SQLite 3.45.3, the read-only flag and default flags, `Statement::readonly()`, `InterruptHandle`, `Send` and `!Sync`, no Arrow output, iOS not verified for `bundled`, the `sqlx` options and MSRV, sqlx SQLite cancellation not verified, and the `libsqlite3-sys` conflict.
- [technology-evaluation.md](../architecture/technology-evaluation.md) "Implications for Phase 1 and 2", items 1 and 4: `rusqlite` with `bundled` and the open flags, no `sqlx` SQLite in the same workspace, ADBC later, the trait shape, and the warehouse trigger.
- [audit.md](../migration/audit.md) section 7 "Attach connectors": the TypeScript oracle reaches SQLite through a read-only DuckDB `ATTACH`.
- [audit.md](../migration/audit.md) section 2.4: "Attach SQLite" is implemented and tested, "Attach Postgres" and "Attach MySQL" are partially tested.
- [ROADMAP.md](../../ROADMAP.md) "Phase 1 - Rust foundation" and "Principles": one read-only SQLite connector, and DuckDB not as a gateway.
- [master-prompt.md](../master-prompt.md) section 7 "Database Connectivity Architecture": ADBC-first where practical, capability reporting, optional Cargo features, and no blocking native libraries on async runtime threads.
