# ADR 0003: Arrow data plane and Arrow version pin

Status: Accepted (2026-12-15)

## Context

The master prompt makes Apache Arrow the preferred representation for tabular data, with streaming `RecordBatch` results, schema information, bounded buffering, cancellation and backpressure, and it forbids materializing large results without resource controls.
Phase 1 of `ROADMAP.md` asks for a bounded Arrow `RecordBatch` stream result interface.
The TypeScript oracle does the opposite today: every query result is fully materialized as row objects before any cap applies ([audit.md](../migration/audit.md) section 6, "Results are fully materialized").
On the Rust side, arrow-rs ships new majors often: the project states it releases new majors "at most once a quarter", and four majors appeared in roughly eleven months ([technology-evaluation.md](../architecture/technology-evaluation.md) section 1).
Every major is a real API break for some users: 60.0.0 moved schema and field metadata from a `HashMap` to a `Metadata` struct, made FFI struct fields private, made `FFI_ArrowSchema::with_metadata` unsafe and raised the MSRV to 1.88 (section 1).
Two arrow majors in one build produce distinct `RecordBatch` types that do not typecheck against each other, so crates that exchange batches have to agree on a major ("Arrow version compatibility").
Today the latest `duckdb` 1.20001.0 requires `arrow ^60`, `adbc_core` 0.25.0 accepts `>=58, <61`, and `datafusion` 56.0.0 requires `arrow ^60.1.0`, so all three can resolve to `arrow` 60.2.0 ("Arrow version compatibility").
That agreement is recent and temporary: between 2026-08-18 and 2026-10-22 the latest `duckdb` (arrow 58) and the latest DataFusion (arrow 59) could not share `RecordBatch` types.

## Alternatives

### Row values or JSON rows, as in the TypeScript implementation

Results would be returned as rows of dynamically typed values.
This is simple, but it gives up the columnar representation the master prompt asks for, and every Arrow-native engine (DuckDB, ADBC, DataFusion) would need a conversion into rows and back.

### Arrow through the `arrow` facade crate

`noetaxis-core` would depend on `arrow`, which re-exports `arrow-array`, `arrow-schema` and compute crates such as `arrow-cast`, `arrow-arith` and `arrow-string` (section 1).
The core's public API would then be free to expose types from any of those crates, which widens the surface an arrow major upgrade can break.

### Arrow without a workspace pin

Each crate would declare its own arrow requirement.
With two crates this works until the requirements drift apart, after which the build carries two arrow majors whose batches cannot be passed between crates.

### Pin an older major for wider compatibility

Arrow 58 is accepted by `adbc_datafusion` 0.23.0 and `adbc_clickhouse` 0.1.2 ("Arrow version compatibility").
It is not accepted by the latest `duckdb` or `datafusion`, which Phase 2 and later phases are more likely to link.

### Arrow `RecordBatch` streams on `arrow-array` and `arrow-schema`, pinned once

This is the chosen option.

## Choice

Query results will flow as streams of Arrow `RecordBatch`, each stream carrying its `SchemaRef`, yielded batch by batch with bounded buffering rather than materialized whole.
`noetaxis-core` will depend only on `arrow-array` and `arrow-schema`, not on the `arrow` facade, because `RecordBatch`, `SchemaRef` and `RecordBatchReader` all live there (section 1).
`arrow-ipc` will be added only to the crate that actually produces IPC (the daemon protocol or stored artifacts in later phases), and the `ffi` feature of `arrow-array` will be enabled only where a C boundary exists.
The Arrow major will be 60, declared once in `[workspace.dependencies]`, so every crate in the workspace moves together; 60.2.0 is the latest release recorded in the evaluation.
Connector code will use arrow types through what `noetaxis-core` re-exports, so a major upgrade is absorbed in one place.
Each arrow major will be treated as an API change, to be read and planned, not as a routine bump: the cadence is roughly quarterly and 60.0.0 changed schema metadata and FFI types.

When a dependency needs a different arrow major than the workspace, the mismatch will be bridged at that dependency's boundary rather than by holding two majors in the core's API:

- Arrow C Data Interface or C Stream Interface: export with one major's `ffi` / `ffi_stream`, import with the other's.
  The C ABI is frozen by the Arrow specification and the transfer is zero-copy, but it is `unsafe` code.
- Arrow IPC: serialize with one major's `arrow-ipc` and read with the other's.
  It is safe code, but it copies data.

## Trade-offs

Row-oriented drivers will need conversion code: `rusqlite` has no Arrow output, so the SQLite connector will build `RecordBatch` values itself (section 4).
Keeping the core on `arrow-array` and `arrow-schema` does not stop a later dependency from pulling the full `arrow` crate into the build; `duckdb` depends on `arrow ^60` with `ffi` and `prettyprint` (section 2).
The point is to keep the core's public API narrow, not to avoid compiling the rest of arrow-rs.
Any compute kernel the core later needs (casts, comparisons) is a deliberate new dependency rather than something already available.
A single pin means an upgrade can be blocked by the slowest Arrow-native dependency the workspace links: the evaluation's practical rule is that the workspace major is set by the slowest of `duckdb` and `datafusion` that the workspace actually links.
The licenses are `Apache-2.0 AND MIT` for `arrow-array` and `Apache-2.0` for `arrow-schema` (section 1), both permissive.

## Limitations

Phase 1 links neither `duckdb` nor `datafusion`, so the choice of 60 rests on today's compatibility table, not on a build that combines them.
iOS support of arrow-rs is not verified: the evaluation found no statement in its README (section 1).
The cost of converting rows into `RecordBatch` values and the effect of batch size on memory are not measured yet; the master prompt lists Arrow conversion overhead among the performance measurements to make.
The C Stream bridge has not been exercised across two arrow majors in this project; it is the documented route, not a tested one.

## Reversibility

The pin is one entry in `[workspace.dependencies]`, so moving it is a small diff plus whatever the new major breaks in the core's re-exported API.
The pin will be revisited:

- when arrow-rs publishes a new major, after reading its breaking changes;
- when a phase adds an Arrow-native dependency, starting with `duckdb` in Phase 2, whose current release requires `arrow ^60`;
- when any newly added dependency requires a major other than the pinned one.

If a single dependency lags, the default response is a C Stream or IPC bridge at its boundary, not holding the whole workspace back; if the lagging dependency is central (as `duckdb` or `datafusion` would be), the pin waits for it.
Narrowing the core to `arrow-array` and `arrow-schema` is easy to relax later by adding a crate.
Abandoning Arrow as the result representation would be expensive once connectors and the daemon protocol are built on it, and is not expected.

## Evidence

- [technology-evaluation.md](../architecture/technology-evaluation.md) section 1 "arrow-rs": versions 60.2.0, licenses, MSRV 1.88, the "at most once a quarter" major cadence, the breaking changes of 60.0.0, the location of `RecordBatch`, `RecordBatchReader` and the `ffi` / `ffi_stream` modules in `arrow-array`, the frozen C ABI, and iOS not verified.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 2 "duckdb-rs": `duckdb` 1.20001.0 depends on `arrow ^60` with `ffi` and `prettyprint`.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 4 "SQLite: rusqlite vs sqlx": `rusqlite` has no Arrow output.
- [technology-evaluation.md](../architecture/technology-evaluation.md) "Arrow version compatibility": the arrow requirement of each candidate crate, the 2026-08-18 to 2026-10-22 mismatch, the effect of two majors in one build, the C Data / C Stream and IPC bridges, and the "slowest of `duckdb` and `datafusion`" rule.
- [technology-evaluation.md](../architecture/technology-evaluation.md) "Implications for Phase 1 and 2", items 2 and 3: depend on `arrow-array` and `arrow-schema`, declare the major once in `[workspace.dependencies]`, start on 60, and route arrow types through `noetaxis-core`.
- [audit.md](../migration/audit.md) section 6 "DuckDB dependency points and execution assumptions": the TypeScript oracle materializes every result fully.
- [ROADMAP.md](../../ROADMAP.md) "Phase 1 - Rust foundation": a bounded Arrow `RecordBatch` stream result interface.
- [master-prompt.md](../master-prompt.md) section 8 "Apache Arrow Data Plane": Arrow as the preferred representation, streaming, bounded buffering, and no unbounded materialization.
