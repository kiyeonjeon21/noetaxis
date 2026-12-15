# ADR 0002: Initial crate boundaries

Status: Accepted (2026-12-15)

## Context

Phase 1 adds the first Rust code to the repository: a minimal Cargo workspace beside the TypeScript implementation, with core types, a connector interface, a bounded Arrow result interface, one read-only SQLite connector and a `noetaxis` CLI (`ROADMAP.md`, Phase 1).
The roadmap fixes the crate list for that phase as `crates/noetaxis-core` and `crates/noetaxis-cli` only, with no placeholder crates.
The master prompt sketches a long-term layout of sixteen crates, and states in the same section that it is a target, not an instruction to create every crate now.
It asks that modules split into crates only when isolation, compilation, reuse, ownership or dependency management justifies it.
It also requires that the core not depend on a single database engine, and that optional Cargo features or well-defined driver mechanisms keep database libraries from becoming mandatory dependencies.
The SQLite connector will use `rusqlite` with `bundled`, which compiles SQLite from C source, and `libsqlite3-sys` declares `links = "sqlite3"`, so only one copy can be linked in a build ([technology-evaluation.md](../architecture/technology-evaluation.md) section 4).
A workspace also needs one minimum supported Rust version, and the evaluation records the published `rust-version` of some candidate crates but not of others.

## Alternatives

### A single crate

One package would hold both the library and the `noetaxis` binary.
CLI-only dependencies, such as an argument parser, would then become dependencies of every library consumer, and the library could not be embedded without them.

### Two crates, with the SQLite connector inside the CLI crate

`noetaxis-core` would hold only interfaces and types, and the CLI would hold the one real connector.
Library consumers, which the master prompt expects to embed the core without the daemon, could not reuse the connector without depending on the CLI.

### Three crates, with a separate connector crate

A `noetaxis-sqlite` (or `noetaxis-connectors`) crate would hold the SQLite connector.
This gives the cleanest dependency isolation, but it contradicts the Phase 1 crate list in `ROADMAP.md`, and with one connector it is the kind of early split the master prompt warns against.

### The full long-term crate list

Creating the crates of master prompt section 23 up front would produce mostly empty packages, which the master prompt and the roadmap both forbid.

### Two crates, with the SQLite connector in the core behind a feature

The core holds the connector in its own module behind an off-by-default Cargo feature, and the CLI turns the feature on.
This is the chosen option.

## Choice

The initial workspace will contain exactly two crates, and no placeholder crates:

- `crates/noetaxis-core`, a library.
  It will hold core types (source-qualified identifiers that preserve case, metadata types), structured errors, configuration with credential redaction, the connector trait with capability reporting, the bounded `RecordBatch` stream interface, and the SQLite connector.
- `crates/noetaxis-cli`, a binary crate that builds the executable `noetaxis`.
  It will hold argument parsing, output formatting and process concerns, and depend on `noetaxis-core`.

The dependency direction is one way: `noetaxis-cli` depends on `noetaxis-core`, and `noetaxis-core` never depends on `noetaxis-cli`.

The SQLite connector will live inside `noetaxis-core` behind a Cargo feature named `sqlite`.
The feature will be off by default, so the default build of `noetaxis-core` links no database engine.
`noetaxis-cli` will enable `noetaxis-core/sqlite`.
The `rusqlite` dependency will be optional and pulled in only by that feature.

The workspace will declare one `rust-version`, and its rule is: the workspace `rust-version` equals the highest MSRV among the dependencies the workspace actually uses.
The values recorded in [technology-evaluation.md](../architecture/technology-evaluation.md) are `arrow-array` 1.88 and `arrow-schema` 1.88 (section 1), `rusqlite` 1.89.0 (section 4), and a local toolchain of `rustc 1.94.1` (the document header).
From those values alone the workspace `rust-version` would be 1.89.0, which the local toolchain satisfies.
Section 9 of the evaluation records `clap`, `thiserror`, `serde` and `tokio` with version and license only, so their MSRVs were not verified when this ADR was written.
The published values of `clap`, `thiserror` and `serde` have since been read and none is above 1.89.0, while `tokio` is not used yet and stays not verified (see the correction below).
Each of them will have its published `rust-version` read when it is first added, and the workspace value will be raised if it is higher.
The rule is re-applied whenever a dependency is added or its version changes.
A dependency whose MSRV is above the local toolchain, as `datafusion` 56.0.0 is with MSRV 1.95.0 (section 8), cannot be adopted without a toolchain upgrade first.

A crate will be split out of `noetaxis-core` later only when at least one of these holds:

- A second consumer needs part of the core without the rest, for example a daemon or an FFI layer that must not pull in a connector.
- A heavy or native dependency (a database engine, a C or C++ library, a large compute crate) would otherwise reach the core's default build.
- A part needs an independent release cadence or version, for example a protocol crate shared with clients.
- A platform boundary appears, for example code that only builds for one target family.
- Compile time or ownership makes the module a measurable bottleneck inside one crate.

## Trade-offs

Putting the connector in the core keeps Phase 1 at two crates, as the roadmap requires, but the separation between the engine-agnostic core and the SQLite code is a feature flag and a module boundary rather than a crate boundary.
A feature flag is weaker isolation than a crate: nothing in the type system stops core code from reaching into the `sqlite` module by mistake.
Code review and a build of `noetaxis-core` with default features, on its own, are what keep that boundary honest.
A single workspace `rust-version` makes the slowest-moving dependency set the floor for everyone, which is the point of the rule but also means one new dependency can raise it.

## Limitations

The MSRV of `tokio` is not verified, because the workspace does not depend on it yet; adding it re-applies the rule above and may raise the workspace `rust-version`.
That the default build of `noetaxis-core` links no database engine is a design intent that the Phase 1 CI has to check by building `noetaxis-core` alone with default features; a workspace-wide build will not show it, because the CLI turns the feature on.
The split criteria are judgement calls, and none of them is measured yet.

## Reversibility

Splitting a module into its own crate later is a mechanical change: the module moves, `noetaxis-core` re-exports what it must, and the CLI's dependency list changes.
Renaming the `sqlite` feature is cheap while `noetaxis-cli` is its only user and no crate is published.
Merging the two crates back into one would be equally mechanical, but nothing in the plan calls for it.
Raising the workspace `rust-version` is a one-line change; lowering it requires dropping or downgrading whichever dependency set it.

## Evidence

- [ROADMAP.md](../../ROADMAP.md) "Phase 1 - Rust foundation": the crate list is `crates/noetaxis-core` and `crates/noetaxis-cli` only, with no placeholder crates, one read-only SQLite connector and a `noetaxis` CLI.
- [master-prompt.md](../master-prompt.md) section 23: the long-term crate layout is a target, crates split only when justified, and empty placeholder packages are not created.
- [master-prompt.md](../master-prompt.md) section 4 and section 7: the core must not depend on a single database engine, and optional Cargo features keep database libraries from being mandatory.
- [master-prompt.md](../master-prompt.md) section 5: the core library can be embedded without the daemon.
- [technology-evaluation.md](../architecture/technology-evaluation.md) header: the local toolchain is `rustc 1.94.1`, and MSRV means the published `rust-version` field.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 1 "arrow-rs": `arrow-array` and `arrow-schema` 60.2.0 have MSRV 1.88.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 4 "SQLite: rusqlite vs sqlx": `rusqlite` 0.44.0 has MSRV 1.89.0, `bundled` compiles SQLite from C source, and `libsqlite3-sys` declares `links = "sqlite3"`.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 8 "Apache DataFusion": `datafusion` 56.0.0 has MSRV 1.95.0, above the local toolchain.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 9 "Basics (version and license)": `clap`, `thiserror`, `serde` and `tokio` are recorded with version and license only, so their MSRVs are not verified.

## Correction (2026-12-15)

The MSRVs of `clap`, `thiserror` and `serde` were recorded above as not verified.
They have now been read from the published `rust-version` of the versions resolved in the committed `Cargo.lock` (`cargo metadata`):

- `clap` 4.6.10: 1.85.
- `thiserror` 2.0.21: 1.77.
- `serde` 1.0.230: 1.71, and the dev-dependency `serde_json` 1.0.157: 1.71.

None of them is above 1.89.0, so none raises the workspace value.
`tokio` stays not verified, because the workspace does not depend on it.

The predicted workspace `rust-version` of 1.89.0 holds.
Root `Cargo.toml` declares it as `rust-version = "1.89"` in `[workspace.package]`, which Cargo treats as equal to 1.89.0, and both crates inherit it.
It is set by `rusqlite` 0.44.0 (1.89.0), the highest published MSRV in the resolved graph; the next highest are `libsqlite3-sys` 0.41.0 (1.88.0) and the Arrow 60.2.0 crates (1.88).
The sentences in "Choice" and "Limitations" that called these MSRVs unverified were corrected to match.
