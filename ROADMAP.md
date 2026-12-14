# Noetaxis Roadmap

> Understand your data. Continue anywhere.

Noetaxis is a persistent, agent-native data workspace built around an embeddable Rust data intelligence engine.
The long-term vision, principles and constraints are in [`docs/master-prompt.md`](docs/master-prompt.md).
This file holds the plan and its current status.

The intelligence layer is the technical moat.
The persistent workspace is the product.
The cross-device experience is the differentiator.

## Direction change (2026-12-15)

The project was renamed from QueryPad to Noetaxis, and its direction widened.
The QueryPad plan is preserved as [`docs/history/querypad-roadmap.md`](docs/history/querypad-roadmap.md), with all of its measurements.

Three earlier decisions are superseded:

- **"The engine is not rewritten"** (QueryPad step 8, 2026-07).
  The primary production core is now Rust.
  The TypeScript implementation stays as the reference implementation and migration oracle until the Rust core reaches parity, and is measured against, not extended.
- **"A native macOS app is the flagship surface"** (QueryPad step 8).
  The surface is now a persistent execution host (`noetaxisd`) that macOS, iOS and iPadOS clients attach to.
  The macOS app is one client of that host, not the owner of the engine.
- **"Rename gated on trademark and domain clearance"** (QueryPad step 9).
  The GitHub repository and the project documents were renamed on 2026-12-15.
  The TypeScript implementation keeps its runtime identifiers (`querypad` bin, `QUERYPAD_AI_PROVIDER`, MCP server name, `.datactx/`) until the Rust CLI replaces them.
  npm publish and app distribution stay deferred.

## What carries forward

Everything below is built in the TypeScript implementation and is the baseline the Rust core has to match.

| Capability | Where | Status |
|---|---|---|
| Folder discovery and per-column profiling (CSV/Parquet/JSON) | `src/core/discovery`, `src/engine/duckdb` | Built, tested |
| Relationship inference with confidence and per-signal evidence | `src/core/discovery/relationships.ts`, `signals.ts` | Built, tested |
| Semantic model: entities, dimensions, measures with grain, synonyms | `src/core/discovery/semantic-model.ts` | Built, tested |
| Curation layers: `verdicts.json` (joins), `glossary.json` (meaning) | `src/core/discovery/verdicts.ts`, `glossary.ts` | Built, tested |
| Metric compiler with fan-out and ambiguous-join refusal | `src/core/discovery/compile-metric.ts` | Built, tested |
| Term resolution (lexical, optional vector RRF) | `src/core/discovery/term-search.ts` | Built, tested |
| Read-only agent toolkit, shared by `ask` and MCP | `src/core/agent/toolkit.ts` | Built, tested |
| Agent loop with planning and verification passes | `src/core/agent/loop.ts` | Built, eval-measured |
| External Postgres/MySQL/SQLite, read-only via DuckDB ATTACH | `src/engine/attach` | Built, tested |
| MCP server over stdio | `src/adapters/mcp` | Built, tested |
| Eval harness: two trap datasets, engine suite, agent suite, grounding A/B | `src/evals`, `evals/` | Built; engine suites gate CI |

The central claim, that grounding makes an agent more accurate on hard data, was last measured on 2026-07-26: grounded 55/60 runs (91.7%) versus raw-SQL 35/60 (58.3%), **+33.3 points**.
Configuration: hard dataset, 12 cases, repeat 5, verify on, maxSteps 12, Sonnet at default temperature, accuracy-only grading in both arms (`npm run eval:ab:hard`).
On the original, easier dataset the same comparison was a null result (+2.8, inside the noise floor).
Both are previously reported numbers; Phase 0 records them as such, and they must be reproduced before being treated as current.

A native macOS spike exists outside this repository (`kiyeonjeon21/datactx-app`, parked): SwiftTerm behind a `TerminalPane` protocol, libghostty-vt linked and probed, and a data channel that proxies the MCP stdio conversation over an owner-only Unix socket.
Its findings are inputs to Phases 5 and 6.

## Phases

Phases describe architectural dependencies, not a strict sequence.
Security, verification and an early cross-device prototype are not deferred to the end.

| Phase | Goal | Status |
|---|---|---|
| 0 | Repository reconnaissance: factual audit, reproduced baseline | Delivered |
| 1 | Rust foundation: workspace, core types, connector and Arrow interfaces, CLI, CI | Delivered locally; the Rust CI job has not run on GitHub yet |
| 2 | Connectivity and execution: PostgreSQL, DuckDB and local files, execution routing | Planned |
| 3 | Data intelligence migration: profiling, relationships, Data Context Graph, `.datactx` migration | Planned |
| 4 | Persistent daemon and session protocol: workspaces, sessions, events, replay | Planned |
| 5 | Agent and terminal integration: MCP, PTY sessions, structured artifacts, approvals | Planned |
| 6 | Native macOS workspace | Planned |
| 7 | Mobile continuity: iOS and iPadOS clients, device enrollment | Planned |
| 8 | Verification and federation | Planned |
| 9 | Ecosystem expansion | Planned |

### Phase 0 - Repository reconnaissance

Status: delivered.
Each deliverable is in the repository:

- `docs/migration/audit.md`: every capability classified as implemented and tested, partially tested, experimental, planned or unsupported, each checked against source and an executable test rather than against documentation.
  Delivered (sections 2 and 3).
- A recorded baseline: the exit codes and summary numbers of `npm run check`, `npm run test:cli`, `npm run eval:engine` and `npm run eval:engine:hard`, with date and commit.
  Delivered in `docs/migration/audit.md` section 4.
- `docs/migration/datactx-format.md`: the `.datactx/` files, who writes each, and how the two curation layers are re-applied.
  Delivered.
- Dependency and license inventory, technical debt, migration risks.
  Delivered in `docs/migration/audit.md`: the license inventory is section 9 and technical debt is section 10.
  Migration risks have no list of their own; they are recorded as the DuckDB dependency points, the attach behavior and the engine coupling of each algorithm a port has to handle (sections 6 to 8).
- `docs/architecture/technology-evaluation.md`: upstream Rust, Arrow, ADBC, DuckDB, MCP and terminal options, checked against their current upstream sources.
  Delivered.
- Architecture overview and the first architecture decision records under `docs/decisions/`.
  Delivered: `docs/architecture/overview.md` and ADRs 0001 to 0006, indexed in `docs/decisions/README.md`.

### Phase 1 - Rust foundation

Status: delivered on the local branch.
Each deliverable exists and is covered by a test under `crates/`; [`docs/capability-matrix.md`](docs/capability-matrix.md) names the tests.

- A minimal Cargo workspace beside the TypeScript implementation: `crates/noetaxis-core` and `crates/noetaxis-cli` only, no placeholder crates.
  Delivered: the root `Cargo.toml` has exactly these two members.
- Core types: source-qualified identifiers that preserve original case, metadata types, structured errors, configuration with credential redaction.
  Delivered in `crates/noetaxis-core/src/` (`ident.rs`, `metadata.rs`, `error.rs`, `config.rs`).
- A connector interface with explicit capability reporting, and a bounded Arrow `RecordBatch` stream result interface.
  Delivered (`connector.rs`, `capability.rs`, `stream.rs`), including cancellation through a `CancelHandle`.
- One real connector (SQLite, read-only) to prove the interface without mocks.
  Delivered behind the off-by-default `sqlite` feature (`crates/noetaxis-core/src/sqlite.rs`): schema discovery, query execution as a lazily stepped Arrow batch stream, write refusal before a statement is stepped, and cancellation, tested on a committed fixture.
- A `noetaxis` CLI that discovers a SQLite schema and runs read-only queries end to end, refusing writes.
  Delivered as `noetaxis schema <PATH>` and `noetaxis query <PATH> <SQL>` (`crates/noetaxis-cli`).
- CI: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, beside the existing Node job.
  Delivered as the `rust` job in `.github/workflows/ci.yml`, which runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --workspace`, then lints and tests `noetaxis-core` with `--no-default-features`.
  The job exists in the workflow but has not been observed running on GitHub, because nothing from this phase has been pushed yet.

Acceptance: the TypeScript checks still pass unchanged, and the Rust checks pass without suppressed warnings.
Both are checked locally with the commands in [`AGENTS.md`](AGENTS.md); the Node job is unchanged.

Not in Phase 1: PostgreSQL, DuckDB and local-file connectors, the execution router, any intelligence algorithm in Rust, `noetaxisd`, the session protocol and MCP in Rust.

### Phase 2 and later

The scope of each later phase is in [`docs/master-prompt.md`](docs/master-prompt.md) section 27.
Each gets its own milestone plan, with acceptance criteria, when it starts.

The first end-to-end product demonstration is the vertical slice in section 28 of the same document: one PostgreSQL source and one local dataset, queried through the daemon by an agent over MCP, with a second client reattaching to the same session and seeing the same results.
It matters more than connector breadth or desktop polish.

## Principles

- **Use DuckDB, but not as a gateway.**
  Do not build a database or a query engine; run single-source queries in the source database, and use DuckDB for local data and cross-source work.
- **Understanding before UI.**
  A surface that does not advance the understanding engine is a liability.
- **Correctness before apparent intelligence.**
  Observed, inferred, user-approved and verified knowledge stay distinguishable, and deterministic checks beat model assertions.
- **Measure, and report honestly.**
  Every claimed improvement comes with its configuration and its validity checks, and a null result is reported as one.
- **Local-first.**
  No mandatory hosted service; credentials and data stay on the execution host.
- **Agent-native, not agent-exclusive.**
  Everything an agent can do through Noetaxis, a person can do without a model.
