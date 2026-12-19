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
The earlier plan is preserved as [`docs/history/typescript-roadmap.md`](docs/history/typescript-roadmap.md), with all of its measurements.

Three earlier decisions are superseded:

- **"The engine is not rewritten"** (step 8 of the earlier plan, 2026-07).
  The primary production core is now Rust.
  The TypeScript implementation served as the reference implementation and migration oracle through Phase 4 and is retired ([ADR 0026](docs/decisions/0026-retire-the-typescript-oracle.md)); its last source is at the tag [`typescript-final`](https://github.com/kiyeonjeon21/noetaxis/tree/typescript-final).
- **"A native macOS app is the flagship surface"** (step 8 of the earlier plan).
  The surface is now a persistent execution host (`noetaxisd`) that macOS, iOS and iPadOS clients attach to.
  The macOS app is one client of that host, not the owner of the engine.
- **"Rename gated on trademark and domain clearance"** (step 9 of the earlier plan).
  The GitHub repository and the project documents were renamed on 2026-12-15.
  The earlier runtime identifiers were retired with the TypeScript implementation; only the `.datactx/` format remains, as an import.
  App distribution stays deferred; from version 0.5.0 on, the command-line binaries are published as GitHub releases (README, "Releases").

## What carries forward

Everything below was built in the TypeScript implementation; the paths are those at the tag [`typescript-final`](https://github.com/kiyeonjeon21/noetaxis/tree/typescript-final).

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

Phase 3 ported per-column profiling, relationship inference, the semantic model, both curation layers, the metric compiler, lexical term resolution and the engine suites to the Rust core; [`docs/capability-matrix.md`](docs/capability-matrix.md) names the Rust tests of each.
Phase 2 replaced the attach path with native PostgreSQL and SQLite connectors.
The folder scan (the Rust commands take data files as arguments), embeddings for vector term resolution, MySQL, the agent toolkit and loop and the agent suite are not ported.
The MCP server has a successor in Phase 5, `noetaxis mcp`, with read-only discovery tools of its own and `execute_query`, which runs one read-only query as workspace state under the daemon's query policy, the closest counterpart of the toolkit's `run_sql`; `query_metric` and `sample_table` have no counterpart yet.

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
| 1 | Rust foundation: workspace, core types, connector and Arrow interfaces, CLI, CI | Delivered and merged into `main` (PR #30); the Rust CI job passes on GitHub |
| 2 | Connectivity and execution: PostgreSQL, DuckDB and local files, execution routing | Delivered and merged into `main` (PR #31); its CI jobs pass on GitHub |
| 3 | Data intelligence migration: profiling, relationships, Data Context Graph, `.datactx` migration | Delivered and merged into `main` (PR #32); its CI jobs pass on GitHub. Profiling, relationship discovery, the semantic model, curation, term resolution, the metric compiler and the engine evaluation are ported, and profiling and discovery run natively on SQLite, DuckDB and PostgreSQL within a row budget; a versioned Data Context Graph keeps statuses, revisions and decisions; `.datactx` folders import into it, and a graph exports and imports as one portable document |
| 4 | Persistent daemon and session protocol: workspaces, sessions, events, replay | Delivered in [pull request #34](https://github.com/kiyeonjeon21/noetaxis/pull/34): `noetaxisd` keeps workspaces, sessions, sources, queries, artifacts and a sequenced event log, recovers after a restart and enrolls devices over TLS, with session protocol version 1 and the `noetaxis daemon` client on it; vertical slice steps 1 to 8 and 11 to 18 were covered by `the_vertical_slice_runs_on_two_clients_against_postgres_and_a_local_dataset` in `crates/noetaxis-cli/tests/daemon_slice.rs`, and steps 9 and 10, the MCP agent, came with Phase 5, which runs all 18 steps in the same test |
| 5 | Agent and terminal integration: MCP, PTY sessions, structured artifacts, approvals | Delivered: the daemon's PTY host with libghostty-vt terminal emulation (ADRs 0027 to 0029), `noetaxis mcp`, a stdio MCP server with nine read-only discovery tools over five new read operations of session protocol version 1 (ADRs 0030 to 0033), and agent queries: the tools `execute_query` and `inspect_artifact` over a new agent query operation of version 1, attributed by the daemon to the principal it authenticated, with artifact provenance and a per-workspace query policy (ADRs 0034 to 0038), so the vertical slice runs all 18 steps, the agent included; and approvals: the tool `propose_semantic_correction` proposes a verdict on a relationship, which only a person's approval from the local owner or an enrolled device writes to the graph, with per-workspace approval rules and a deny-only timeout (ADR 0039); and persistent Terminal blocks: processes `noetaxisd` runs on pseudo-terminals that survive client disconnects, give every client the same output and a later client the exact current screen, and take remote input only from a device holding the terminal input grant (ADR 0040); and Agent blocks: Claude Code run headless by the daemon's Claude Code adapter, one process per turn, whose messages, tool calls, results and session become a transcript every client reads, whose tool permissions go through the approvals under the workspace's allow list, and which any client, an enrolled device included, continues (ADR 0041); `the_vertical_slice_runs_on_two_clients_against_postgres_and_a_local_dataset` runs the 18 steps, and the last milestone ran the built binaries by hand with Claude Code 2.1.353 and Codex CLI 0.177.3 and recorded [docs/performance/phase-5-baseline.md](docs/performance/phase-5-baseline.md) |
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

Status: delivered, and merged into `main` in pull request #30 (merge commit 8454115).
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
  The job first ran on GitHub on 2026-12-15, on pull request #30 at commit 2940b98, and passed.

Acceptance: the TypeScript checks still pass unchanged, and the Rust checks pass without suppressed warnings.
Both are checked locally with the commands in [`AGENTS.md`](AGENTS.md); the Node job is unchanged.

Not in Phase 1: PostgreSQL, DuckDB and local-file connectors and the execution router, which Phase 2 delivers, and any intelligence algorithm in Rust, `noetaxisd`, the session protocol and MCP in Rust.

### Phase 2 - Connectivity and execution

Status: delivered, and merged into `main` in pull request #31 (merge commit e76aafb).
On GitHub the `verify`, `rust`, `rust-duckdb-only` and `parity` jobs all passed on 2026-12-15, at commit c07fd86.
Each deliverable exists and is covered by a test; [`docs/capability-matrix.md`](docs/capability-matrix.md) names the tests.

- A DuckDB connector for local data.
  Delivered behind the off-by-default `duckdb` feature of `noetaxis-core` (`crates/noetaxis-core/src/duckdb.rs`): one or more CSV, Parquet or JSON files queried together, each as a view named by its file stem, or one DuckDB database file opened read-only, in a session that reads nothing else, reaches no network and loads no extension ([ADR 0007](docs/decisions/0007-embedded-duckdb.md)).
- A PostgreSQL connector.
  Delivered behind the off-by-default `postgres` feature (`crates/noetaxis-core/src/postgres.rs`): a `postgres://` or `postgresql://` URL over TLS, discovery from `pg_catalog`, every listed type mapped to Arrow exactly or refused, two read-only layers and cancellation on the server, tested against a real `postgres:18.7` server started by `scripts/postgres-fixture.sh` ([ADR 0009](docs/decisions/0009-postgresql-connector.md)).
- An execution router.
  Delivered as the module `route` of `noetaxis-core`, which compiles with no feature: one SQLite database runs on SQLite, one PostgreSQL database natively on its server, and a DuckDB database file or one or more data files on embedded DuckDB ([ADR 0008](docs/decisions/0008-execution-routing.md)).
- Resource controls.
  Delivered as per-query row limits and statement timeouts on all three connectors, and an explicit memory limit and thread count for embedded DuckDB; a limit that is hit ends the result with an error of its own, never silently.
- The CLI.
  Delivered: `noetaxis schema` and `noetaxis query` accept every source above, `noetaxis query --route` prints the routing decision without running the query, and `noetaxis query` takes five limit flags and exits with status 3 for a row limit and 4 for a statement timeout.
- A parity check against the TypeScript oracle.
  Delivered as `test/parity/rust-parity.test.ts`, now `crates/noetaxis-cli/tests/typescript_parity.rs` on the oracle's captured output, which compares the discovery and query results of the Rust binary on `fixtures/data/{users,payments,events}.csv` with those of the code in `src/`, after the recorded normalizations; the command is in [`AGENTS.md`](AGENTS.md).
- CI.
  The `rust` job in `.github/workflows/ci.yml` also lints and tests the `sqlite` and `postgres` features on their own and runs the PostgreSQL tests against a service container, a new `rust-duckdb-only` job lints and tests the `duckdb` feature on its own, and a new `parity` job runs the parity check.
  All of these jobs passed on GitHub on 2026-12-15.

Not in Phase 2: cross-source execution, such as a join of a PostgreSQL table with a local file, which the router refuses and which belongs to Phase 8; any intelligence algorithm in Rust, which Phase 3 adds; `noetaxisd`, the session protocol and MCP in Rust.

### Phase 3 - Data intelligence migration

Status: delivered, and merged into `main` in pull request #32 (merge commit a112f58).
On GitHub the `verify`, `rust`, `rust-duckdb-only` and `parity` jobs all passed on 2026-12-16, at commit 2786a4e.
Its milestones port the oracle's deterministic intelligence into the engine-agnostic module `intelligence` of `noetaxis-core`, which compiles with no feature and links no engine, and add the Data Context Graph in the module `graph`, whose SQLite store sits behind the `graph-store` feature.
Its decisions are recorded in [ADR 0010](docs/decisions/0010-intelligence-engine-boundary.md) (the crate boundary, following [ADR 0002](docs/decisions/0002-initial-crate-boundaries.md)), [ADR 0011](docs/decisions/0011-semantic-layer-and-engine-evaluation.md) (the semantic layer and the engine evaluation), [ADR 0012](docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md) (the profiling dialect and the row budget), [ADR 0013](docs/decisions/0013-data-context-graph-model-and-storage.md) (the graph model and its storage), [ADR 0014](docs/decisions/0014-knowledge-status-and-revision-semantics.md) (knowledge status and revisions) and [ADR 0015](docs/decisions/0015-datactx-import-and-portable-graph-export.md) (the `.datactx` import mapping and the portable form).
[`docs/capability-matrix.md`](docs/capability-matrix.md) names the tests of each deliverable.

- Column profiling and relationship discovery.
  Delivered as `noetaxis profile` and `noetaxis discover`, each printing one JSON document, compared with the oracle by the parity check on `fixtures/data`, `evals/dataset` and `evals/dataset-hard`.
- The semantic model, verdicts and glossary curation, the term catalog and lexical term resolution, and the metric compiler with fan-out and ambiguous-join refusal.
  Delivered as `noetaxis model`, `noetaxis resolve` and `noetaxis metric`, which take a verdicts file and a glossary file and apply them in the oracle's order; the parity check also compares the semantic model on the three datasets.
- The deterministic engine evaluation.
  Delivered as `noetaxis eval engine`, which passes 18/18 cases on `evals/dataset` and 25/25 on `evals/dataset-hard` with `evals/glossary-hard.json`, graded as the oracle grades them; [`docs/migration/engine-eval.md`](docs/migration/engine-eval.md) records the commit measured and the date.
- Native profiling and relationship discovery on every connector, within a resource budget.
  Delivered: each connection names its SQL dialect and the engine writes its statements for it, so `noetaxis profile` and `noetaxis discover` run on a SQLite database, a DuckDB database file, data files and a PostgreSQL URL.
  A row budget, 1,000,000 rows by default and set with `--row-budget`, bounds what is read from each table, a larger table is profiled on a sample, and every statistic is marked exact, sampled or estimated with the sample size.
  A table the role may not read and a column that cannot be read are reported as observations while the rest is profiled; declared foreign keys are reported as relationships of kind `declared` with their constraint, apart from inferred ones, each with provenance and an observation time; discovery over more than one source is refused until Phase 8.
  Both engine evaluations still pass 18/18 and 25/25, and the parity check compares the same profiles and relationships with the oracle, with the added keys recorded as intended differences ([ADR 0012](docs/decisions/0012-profiling-dialect-layer-and-resource-budget.md)).
- A versioned Data Context Graph.
  Delivered as the module `graph` of `noetaxis-core` and `noetaxis discover --graph <FILE>`: each run is recorded into one SQLite file in WAL mode, at a path the user names and never inside a `.datactx` folder, as a new revision of typed nodes and edges, and earlier revisions stay readable ([ADR 0013](docs/decisions/0013-data-context-graph-model-and-storage.md)).
  The file carries its schema version: an older file is migrated, and a newer one is refused unchanged.
- Knowledge status, decisions and conflicts.
  Delivered: every node and edge has an explicit status, `declared`, `observed`, `inferred`, `generated` or `approved`, and only a decision writes `approved`, through one approval path, whether a user made it with `noetaxis graph accept` or `graph reject` or it comes from an imported verdicts.json or export ([ADR 0014](docs/decisions/0014-knowledge-status-and-revision-semantics.md)).
  `noetaxis graph accept` and `graph reject` record a decision on a relationship, which later runs keep unchanged; a run that contradicts a decided relationship records a conflict and marks it stale, and `noetaxis graph show` prints the statuses, decisions and conflicts.
- The `.datactx` import.
  Delivered as `noetaxis graph import-datactx`, which reads schema.json, relationships.json, semantic-model.json, verdicts.json and glossary.json of a `.datactx` folder the oracle's `inspect` wrote and records them in one transaction, its verdicts as decisions and its glossary as generated terms, each item with the file it came from ([ADR 0015](docs/decisions/0015-datactx-import-and-portable-graph-export.md)).
  `crates/noetaxis-cli/tests/typescript_import.rs` imports the folders the oracle itself wrote for the three datasets.
- A portable export and import.
  Delivered as `noetaxis graph export`, one versioned JSON document with every revision and the whole decision history ([`docs/graph-export-format.md`](docs/graph-export-format.md)), and `noetaxis graph import`, which reads it into an empty graph file that then exports the same bytes ([ADR 0015](docs/decisions/0015-datactx-import-and-portable-graph-export.md)).
- An end-to-end acceptance test.
  Delivered as `test/parity/acceptance.test.ts`, now `crates/noetaxis-cli/tests/typescript_acceptance.rs`, which runs the built binary on `evals/dataset-hard` through profiling, discovery into a graph, one accepted and one rejected relationship kept across a second run, the import of the `.datactx` folder the oracle's `inspect` wrote with the same verdicts, which gives the same keys, statuses and decisions, and an export and import that give the same bytes; the command is in [`AGENTS.md`](AGENTS.md).
- CI.
  The `rust` job in `.github/workflows/ci.yml` runs the parity, `.datactx` import and acceptance tests in its workspace `Test` step, and also lints and tests the `graph-store` feature on its own; the workspace `Test` step runs the graph tests that need a connector and the PostgreSQL test that keeps the password out of graph files and exports.

Not delivered in Phase 3: YAML rendering of the semantic model, `explain`, the OKF export, embeddings, `enrich` and the agent suites.
`noetaxisd`, the session protocol, MCP in Rust and cross-source discovery belong to later phases.

### Phase 4 - Persistent daemon and session protocol

Status: delivered in [pull request #34](https://github.com/kiyeonjeon21/noetaxis/pull/34).
It adds two crates, `crates/noetaxis-daemon` with the binary `noetaxisd` and `crates/noetaxis-protocol`, and the `noetaxis daemon` group of subcommands to the CLI, and its decisions are ADRs 0016 to 0025, indexed in [`docs/decisions/README.md`](docs/decisions/README.md).
[`docs/capability-matrix.md`](docs/capability-matrix.md) names the tests of each deliverable, and a test, `crates/noetaxis-daemon/tests/capability_matrix.rs`, fails when a test a Phase 4 row cites does not exist.

- A persistent execution host.
  Delivered as `noetaxisd run`, which runs in the foreground on one owner-only state directory that one daemon locks, and runs routed read-only queries on the existing router and connectors on blocking threads, within per-daemon and per-source limits ([ADR 0016](docs/decisions/0016-daemon-crate-boundary-and-process-model.md), [ADR 0017](docs/decisions/0017-workspace-store-and-state-directory.md)).
- Workspaces, sessions and event persistence.
  Delivered as a workspace store, one SQLite database in WAL mode with versioned migrations, that records exactly one sequenced event in the transaction of each state change, with opaque prefixed IDs ([ADR 0017](docs/decisions/0017-workspace-store-and-state-directory.md), [ADR 0018](docs/decisions/0018-identity-format-and-event-sequence.md)).
- Protocol negotiation, snapshots and replay.
  Delivered as session protocol version 1, the wire types of `noetaxis-protocol` and the specification [`docs/protocol/v1.md`](docs/protocol/v1.md), whose every example a test parses and whose every error code, event type, close code, stream message and path a test checks against the crate: HTTP/1.1 requests with JSON bodies, a snapshot with the sequence number it reflects, and an event stream over WebSocket that replays from a cursor and then follows live, with idempotency keys and event retention ([ADR 0019](docs/decisions/0019-local-transport-and-local-authentication.md), [ADR 0020](docs/decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md)).
- Sources, queries and artifact references.
  Delivered: a workspace registers sources, with passwords kept in a secret backend and never in the store ([ADR 0021](docs/decisions/0021-credentials-and-secret-storage.md)), discovers them into one graph file per source ([ADR 0022](docs/decisions/0022-workspace-graph-location.md)), runs SQL blocks as queries with explicit execution states and cancellation, and keeps each completed result as an Arrow IPC artifact read by pages, apart from the events ([ADR 0023](docs/decisions/0023-artifact-storage-and-portable-export.md), [ADR 0024](docs/decisions/0024-execution-states-recovery-and-shutdown.md)).
- Client reconnect, recovery and shutdown.
  Delivered: work keeps running when a client disconnects, a client reattaches by session ID and resumes the event stream from its cursor, a restart records every unfinished query as `interrupted` and never runs it again, and SIGTERM or SIGINT stops the daemon gracefully ([ADR 0024](docs/decisions/0024-execution-states-recovery-and-shutdown.md)).
  `noetaxisd backup`, `export` and `restore` copy the store online and move a state directory with its artifacts.
- Local and remote authentication.
  Delivered: a local client reads a token minted by each run from the owner-only state directory, and with `--remote-listen` the daemon also serves the protocol over TLS to devices that enrolled with a single-use token from `noetaxisd device token` and pin its certificate fingerprint; `noetaxisd device list` and `device revoke` manage them ([ADR 0025](docs/decisions/0025-remote-transport-and-device-authentication.md)).
  [`docs/security/threat-model.md`](docs/security/threat-model.md) states eight threats with the test or the open gap of each, and a test checks every test it cites.
- A minimal client.
  Delivered as `noetaxis daemon`, with the groups `workspace`, `session`, `source`, `block`, `query` and `artifact` and the commands `attach`, `snapshot`, `follow` and `enroll`, which talks to the daemon over the protocol crate only, locally with `--state-dir` or as an enrolled device with `--device`.
- An operator guide and a performance baseline.
  [`docs/guides/operator.md`](docs/guides/operator.md) starts the daemon, works with a workspace, enrolls a device, backs up, exports and restores, and stops it.
  [`docs/performance/phase-4-baseline.md`](docs/performance/phase-4-baseline.md) records the startup time to ready, the idle resident memory, the release binary size and the added latency of a small query through the protocol beside the CLI on one machine, as a baseline and not as targets, taken with `scripts/perf-baseline.sh`.

The first end-to-end product demonstration is the vertical slice in section 28 of [`docs/master-prompt.md`](docs/master-prompt.md): one PostgreSQL source and one local dataset, queried through the daemon by an agent over MCP, with a second client reattaching to the same session and seeing the same results.
It matters more than connector breadth or desktop polish.
In Phase 4, `the_vertical_slice_runs_on_two_clients_against_postgres_and_a_local_dataset` in `crates/noetaxis-cli/tests/daemon_slice.rs` covered steps 1 to 8 and 11 to 18 with two `noetaxis daemon` clients, one local and one enrolled as the device `mobile` over pinned TLS, against the PostgreSQL fixture and a local CSV dataset.
Steps 9 and 10, an agent connected over MCP requesting a query, needed the query tool that Phase 5 added; the same test now runs all 18 steps, with a scripted MCP client as the agent (see Phase 5 below).
The cross-device suite gives each case of the master prompt's "Cross-device evaluation" (section 26), as the Phase 4 scope lists them in its section 9, a named test against a real `noetaxisd` over real sockets, and [docs/cross-device-tests.md](docs/cross-device-tests.md) maps each case to its test and to "state recovery" or "continuation of running work".

Not in Phase 4: MCP and agent integration, PTY sessions and terminal blocks, the native clients, QR display of the enrollment payload, a relay or hosted mode and cross-source execution.
That a committed change survives a host power loss is not verified ([ADR 0017](docs/decisions/0017-workspace-store-and-state-directory.md)).

### Phase 5 - Agent and terminal integration

Status: delivered, in seven milestones, with the vertical slice running all 18 steps.
Its parts live where [ADR 0027](docs/decisions/0027-phase-5-crate-boundary.md) puts them, with no new crate.

- A PTY host and terminal emulation on the execution host.
  Delivered as the daemon's module `terminal`: a child on its own PTY with resize, signals and reaping, and a libghostty-vt terminal whose snapshot restores the screen cell for cell ([ADR 0028](docs/decisions/0028-pty-host-and-terminal-emulation.md), [ADR 0029](docs/decisions/0029-rust-version-1-96.md)).
  The Terminal blocks below put it to use.
- An MCP server with read-only discovery tools.
  Delivered as `noetaxis mcp`, a stdio MCP server in the CLI on the `rmcp` SDK that an external agent launches, bound to one workspace and one open session of a running `noetaxisd`, reaching it as a local client or as an enrolled device over pinned TLS, and never depending on the daemon crate ([ADR 0031](docs/decisions/0031-mcp-server-placement-and-transport.md), [ADR 0032](docs/decisions/0032-mcp-agent-identity-and-attribution.md)).
  Its nine discovery tools list the sources, describe the schema and a table, list relationships, read the semantic model and its metrics, resolve a business term, validate SQL by its route and the read-only check without running it, and retrieve verified knowledge, only `declared` and `approved` items; every result is bounded and says whether it was cut, and every failure is a tool result with a stable code ([ADR 0033](docs/decisions/0033-mcp-read-tools-and-output-bounds.md), [`docs/mcp/`](docs/mcp/README.md)).
  The tools use five read operations added to session protocol version 1 ([ADR 0030](docs/decisions/0030-protocol-read-operations-for-discovery.md)).
  Streamable HTTP is decided against for now; the server speaks stdio only.
- Agent queries as workspace state.
  Delivered as the tools `execute_query`, which runs one read-only query and answers its IDs, schema, row count and a bounded preview, never the whole result, and `inspect_artifact`, which reads a bounded page of an artifact of the bound workspace ([ADR 0038](docs/decisions/0038-mcp-query-tools.md)).
  The execute tool calls a new operation of session protocol version 1, `POST /v1/sessions/{session_id}/agent-queries` with the agent's idempotency key, which creates an SQL block and queues its query in one keyed write and runs it through the daemon's existing execution path and read-only check ([ADR 0036](docs/decisions/0036-agent-query-operation-is-additive-to-protocol-version-1.md)).
  Every request of that operation is an agent request, and the daemon records with the query, every event of it, its artifact and its Table block an attribution naming the principal it authenticated, the local owner or the enrolled device, the workspace, the session and the client label marked as reported by the client ([ADR 0034](docs/decisions/0034-agent-request-identification-and-attribution.md)); the artifact's provenance names the agent, the session and the producing query ([ADR 0035](docs/decisions/0035-artifact-provenance.md)).
  The result is readable by every attached client, local or enrolled device, and `noetaxis daemon follow` and `artifact show` print the attribution.
- A query policy for agent queries.
  Delivered as the daemon's module `policy`, which decides every agent query before anything is written, whoever sends it: per workspace, rows and result bytes are capped with `truncated` true, the statement timeout and a source outside the allowed set are denied, with finite defaults of 10000 rows, 16 MiB, 30 seconds and every source of the workspace ([ADR 0037](docs/decisions/0037-query-policy-engine.md)).
  The administrative command `noetaxisd workspace policy` sets it on the state directory; the protocol reads it and no protocol operation or MCP tool writes it, so neither an agent nor an enrolled device can loosen it, and text in a statement, a label or the rows changes no outcome.
- Approvals and semantic correction proposals.
  Delivered as the tool `propose_semantic_correction`, which proposes a verdict, `accepted` or `rejected`, on one relationship of a discovered source's graph and waits for a person's decision, over a new operation of session protocol version 1, `POST /v1/sessions/{session_id}/correction-proposals` ([ADR 0039](docs/decisions/0039-policy-and-approvals.md)).
  The daemon keeps each proposal as an approval, `pending` and then `approved` or `denied` exactly once, each transition one event, listed, shown and answered with `noetaxis daemon approval` by the local owner or an enrolled device, and recorded with the authenticated principal as its decider; no MCP tool answers one.
  Only an approval writes the verdict to the graph, through `GraphStore::decide`, the one decision path of [ADR 0014](docs/decisions/0014-knowledge-status-and-revision-semantics.md); a denial or the workspace's approval timeout, 5 minutes by default, changes nothing, and a timeout, a restart or a shutdown never approves.
  The policy module answers allow, deny or needs approval: a semantic correction always needs approval, and the rules later milestones enforce are stored and decided already, a per-workspace Claude Code allow list, empty by default, set with `noetaxisd workspace approvals`, and a per-device terminal input grant, none by default, granted and revoked with `noetaxisd device grant-terminal-input` and `revoke-terminal-input` and shown by `noetaxisd device list`.
- The vertical slice with its agent.
  `the_vertical_slice_runs_on_two_clients_against_postgres_and_a_local_dataset` in `crates/noetaxis-cli/tests/daemon_slice.rs` runs all 18 steps of section 28 of [`docs/master-prompt.md`](docs/master-prompt.md) against the PostgreSQL fixture: in steps 9 and 10 a scripted MCP client launches `noetaxis mcp`, discovers the sources and runs its query with `execute_query`, and from step 11 on both clients, the local one and the device `mobile` over pinned TLS, read that query's attributed events, its Table block and its artifact with its provenance.

- Persistent Terminal blocks.
  Delivered as terminal blocks of session protocol version 1, added under its compatibility rules: create, show, snapshot, follow the output, send input, resize and signal ([ADR 0040](docs/decisions/0040-persistent-terminal-blocks.md), [docs/protocol/v1.md](docs/protocol/v1.md), "Terminals").
  `noetaxisd` owns each terminal's PTY and process, which keep running with no client attached; every client following the output WebSocket gets the same bytes at the same output offsets, and a client that attaches later takes a snapshot, a cell grid of the exact current screen with the offset it reflects, and follows from it with no gap and no duplicate.
  The last resize wins, every allowed principal's input is written whole in arrival order, the scrollback is capped in bytes with the drop recorded, and the screen is persisted in the state directory at most every 500 ms; a graceful stop or a `kill -9` and restart records a running terminal `interrupted` once with its last persisted screen, and nothing is restarted.
  Creating, typing, resizing and signalling from an enrolled device need the terminal input grant, decided by the policy module at every request; the process gets only an allowlisted environment, and its output never becomes a structured result.
  `noetaxis daemon terminal` is the client, and [docs/guides/operator.md](docs/guides/operator.md) shows how to run Codex in a Terminal block with `noetaxis mcp` configured for that run only.
  [docs/cross-device-tests.md](docs/cross-device-tests.md), "Terminal blocks", maps each terminal case to its test.

- The Claude Code adapter and Agent blocks.
  Delivered as Agent blocks of session protocol version 1, added under its compatibility rules: create, show, send a message, resume, read the transcript by pages, and the tool permission request of the block's MCP server ([ADR 0041](docs/decisions/0041-claude-code-adapter.md), [docs/protocol/v1.md](docs/protocol/v1.md), "Agent blocks").
  The daemon's module `agent` runs Claude Code headless, one process per turn, with print mode, stream-json input and output, a run-local MCP configuration in its state directory with `--strict-mcp-config`, the Manual permission mode pinned over the user's settings, the permission prompt tool of `noetaxis mcp` bound to the block and, after the first turn, `--resume` with the recorded session ID; every flag is taken from the help of Claude Code 2.1.353 or its documentation, none skips its permission checks, the environment is an allowlist, and Claude Code's own configuration is never read or written.
  Its messages, tool calls with bounded results, progress, session ID, permission requests and outcomes and turn results become an append-only transcript and events every attached client sees; a tool on the workspace's Claude Code allow list is allowed at once, any other waits for an approval anyone attached decides, and the timeout denies.
  A message or resume from any client, an enrolled device included, continues the session; a graceful stop or a `kill -9` and restart records a running block `interrupted` once with its transcript, and only a client starts Claude Code again.
  An agent query made through the block's MCP server names the block as its artifact's `origin_block_id`.
  `noetaxis daemon agent` is the client, and the tests replay a transcript captured from Claude Code through a fake executable against a real `noetaxisd`; [docs/cross-device-tests.md](docs/cross-device-tests.md), "Agent blocks", maps each case to its test.

- A hand run, a performance record and the closing checks.
  The last milestone ran the binaries built from its branch by hand with the installed Claude Code 2.1.353 and Codex CLI 0.177.3, following [docs/guides/operator.md](docs/guides/operator.md): Claude Code over MCP with a run-local `--mcp-config` discovering the sources and running a query, the event and Table block seen by the local client and by an enrolled device, an Agent block with one permission approved and one denied from the device, a full-screen Terminal block detached and reattached from the device with the same screen, Codex in a Terminal block with the Noetaxis MCP server configured for that run only, and a `kill -9` and restart that records the terminal and the Agent block `interrupted` with the earlier artifacts and events intact; `~/.claude/settings.json`, `~/.codex/config.toml` and the MCP servers Claude Code and Codex know stayed unchanged, and the guide was corrected where the run differed from it.
  [docs/performance/phase-5-baseline.md](docs/performance/phase-5-baseline.md) records, as a baseline and not as targets, the latency of a small query through the `execute_query` MCP tool beside the protocol and the CLI, the echo latency of a terminal block, the snapshot size and time of a full-screen terminal, the idle resident memory with one terminal and one Agent block, and the release binary sizes of `noetaxisd` and `noetaxis`, taken with the same `scripts/perf-baseline.sh` as the Phase 4 record, which keeps its own values.
  `scripts/daemon-stress.sh` runs the daemon test binaries repeatedly in parallel under CPU contention, and the races it exposed were fixed at their cause.
  [docs/security/threat-model.md](docs/security/threat-model.md) covers the end of Phase 5, with remote command execution, prompt injection and data exfiltration through agent tools, and maps every surface to the test that scans it for a secret; [docs/capability-matrix.md](docs/capability-matrix.md) names the tests of every Phase 5 capability, and a test checks each.

### Phase 6 and later

The scope of each later phase is in [`docs/master-prompt.md`](docs/master-prompt.md) section 27.
Each gets its own milestone plan, with acceptance criteria, when it starts.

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
