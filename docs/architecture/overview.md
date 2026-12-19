# Noetaxis architecture overview

## Status

The Phase 1 Rust foundation exists under `crates/`: the two crates `noetaxis-core` and `noetaxis-cli`, the core types, the connector and Arrow stream interfaces, one read-only SQLite connector and the `noetaxis` CLI with `schema` and `query`.
Phase 2 adds to it a contained, read-only DuckDB connector for local data files and DuckDB database files, a read-only PostgreSQL connector, an execution router that the CLI uses to pick the engine, per-query resource limits, and parity tests of the CLI against the retired TypeScript implementation.
Phase 3, merged into `main` in pull request #32, adds an engine-agnostic intelligence engine in `noetaxis-core` that ports column profiling, relationship discovery, the semantic model, verdicts and glossary curation, term resolution, the metric compiler and the grading of the engine evaluation, and the CLI exposes it with `profile`, `discover`, `model`, `resolve`, `metric` and `eval engine`.
Profiling and relationship discovery run natively on SQLite, DuckDB and PostgreSQL, in the SQL dialect each connection reports, within a row budget, and report unreadable tables and columns as observations and declared foreign keys apart from inferred relationships.
The core also holds the Data Context Graph, which records discovery run after run in a graph file, keeps an explicit status for every item and the user's decisions on relationships, imports a `.datactx` folder the oracle wrote, and exports and imports a whole graph as one portable, versioned JSON document.
An end-to-end acceptance test, `crates/noetaxis-cli/tests/querypad_acceptance.rs`, runs the built `noetaxis` binary on `evals/dataset-hard` through profiling, discovery into a graph, an accepted and a rejected relationship kept across a second run, the import of a captured `.datactx` folder with the same verdicts and a byte-equal export and import round trip.
Phase 4, delivered in [pull request #34](https://github.com/kiyeonjeon21/noetaxis/pull/34), adds the daemon crate `noetaxis-daemon` with its binary `noetaxisd`, and session protocol version 1 with its crate `noetaxis-protocol`.
`noetaxisd` is the persistent execution host: it keeps workspaces, sessions, sources, SQL blocks, queries, result artifacts and a sequenced event log in a workspace store, runs and cancels queries, recovers after a restart, stops gracefully, backs up, exports and restores its state directory, and serves the protocol on an authenticated loopback listener and, for enrolled devices, on a remote TLS listener.
The `noetaxis daemon` subcommands of the CLI are its minimal client.
Phase 5 is delivered: the daemon runs persistent terminal blocks on a PTY host with libghostty-vt terminal emulation ([ADR 0028](../decisions/0028-pty-host-and-terminal-emulation.md), [ADR 0040](../decisions/0040-persistent-terminal-blocks.md)), runs Claude Code headless for Agent blocks through its Claude Code adapter ([ADR 0041](../decisions/0041-claude-code-adapter.md)) and keeps approvals that a person answers ([ADR 0039](../decisions/0039-policy-and-approvals.md)), and the CLI's `noetaxis mcp` is a stdio MCP server that offers an external agent read-only discovery tools over the session protocol ([ADR 0030](../decisions/0030-protocol-read-operations-for-discovery.md) to [ADR 0033](../decisions/0033-mcp-read-tools-and-output-bounds.md)) and query tools that run a read-only agent query as workspace state, attributed by the daemon and bounded by its query policy ([ADR 0034](../decisions/0034-agent-request-identification-and-attribution.md) to [ADR 0038](../decisions/0038-mcp-query-tools.md)), and a tool that proposes a semantic correction only a person's approval applies.
Its closing milestone ran the built binaries by hand with Claude Code and Codex and recorded [docs/performance/phase-5-baseline.md](../performance/phase-5-baseline.md).
Where this document describes those, it uses the present tense.
Every other Rust component, crate, binary and interface in it, the native clients among them, is planned, and is described in the future tense.
The TypeScript implementation that preceded the Rust one, named QueryPad, is "the oracle" below: the Rust core was measured against it until it was retired ([ADR 0026](../decisions/0026-retire-the-typescript-oracle.md)).
Its last source is at the tag [`querypad-final`](https://github.com/kiyeonjeon21/noetaxis/tree/querypad-final), and what it did is recorded in [docs/migration/audit.md](../migration/audit.md) and [docs/migration/datactx-format.md](../migration/datactx-format.md).

The phases table in [ROADMAP.md](../../ROADMAP.md) lists Phase 0 as delivered and Phase 1 as delivered and merged into `main` in pull request #30, with its Rust CI job passing on GitHub.
It lists Phase 2 as delivered and merged into `main` in pull request #31 (merge commit e76aafb), with its CI jobs passing on GitHub.
It lists Phase 3 as delivered and merged into `main` in pull request #32 (merge commit a112f58), with its CI jobs passing on GitHub, Phase 4 as delivered in pull request #34, Phase 5 as delivered, and Phases 6 to 9 as planned.
This document does not change any of those statuses.

The architecture follows [docs/master-prompt.md](../master-prompt.md) sections 4 (architectural principles), 5 (high-level system architecture) and 23 (repository architecture).

## Layers

The planned system has six layers.
Arrows in the diagram point from a dependent to what it depends on.
The diagram shows the target shape after Phase 7, not the Phase 1 workspace.

```
  +--------------+   +--------------+   +---------------+
  | macOS client |   |  iOS client  |   | iPadOS client |    clients        Phases 6, 7
  +--------------+   +--------------+   +---------------+
          |                  |                  |
          +------------------+------------------+
                             |
                             v
               +----------------------------+
               | Noetaxis session protocol  |                protocol       Phase 4
               +----------------------------+
                             ^
                             |
               +----------------------------+
               |    noetaxisd (daemon)      |                daemon         Phase 4
               +----------------------------+
                             |
                             v
               +----------------------------+
               |      execution router      |                router         Phase 2
               +----------------------------+
                             |
          +------------------+------------------+
          v                  v                  v
     +---------+      +------------+      +--------------+
     | SQLite  |      | PostgreSQL |      | DuckDB and   |   connectors     Phases 1, 2
     |         |      |            |      | local files  |
     +---------+      +------------+      +--------------+
          |                  |                  |
          +------------------+------------------+
                             |
                             v
               +----------------------------+
               |        libnoetaxis         |                core           Phases 1, 3
               |  types, connector and      |
               |  Arrow interfaces, data    |
               |  intelligence              |
               +----------------------------+

  Surfaces beside the stack:
    noetaxis CLI  (Phase 1)  embeds libnoetaxis and the connectors it enables
    MCP server    (Phase 5)  noetaxis mcp, reaches the daemon through the protocol; nothing depends on a surface
```

The daemon also depends on libnoetaxis directly, and the router depends on libnoetaxis as well as on the connectors; those edges are omitted from the diagram for readability and listed in [Dependency direction](#dependency-direction).

### libnoetaxis (the embeddable Rust core)

Responsibility: libnoetaxis will be the embeddable Rust library that every other layer builds on.
It will own the core types (source-qualified identifiers that preserve original case, metadata types, structured errors, configuration with credential redaction), the connector interface with explicit capability reporting, and the bounded Arrow `RecordBatch` stream result interface.
Since Phase 3 it also owns the data intelligence migrated from the TypeScript implementation: profiling, relationship discovery, the Data Context Graph and the `.datactx` import.
It will be usable embedded in another application without the daemon, as master-prompt.md section 5 requires.

Must not own: any concrete database driver, any LLM provider binding, any daemon, session or network concern, any UI or terminal emulator, and any platform-specific application code.
Engine and model access will reach it through interfaces that a caller supplies.
The TypeScript core already works this way: its discovery algorithms are pure or take an injected `QueryRunner`, and its agent loop takes an injected `complete` function ([docs/migration/audit.md](../migration/audit.md) section 8).

Phase: core types plus the connector and Arrow interfaces are Phase 1 and are delivered; the data intelligence migration into the core is Phase 3.
It exists as the module `intelligence` of `crates/noetaxis-core` ([ADR 0010](../decisions/0010-intelligence-engine-boundary.md)): column profiling and relationship discovery, ported from the TypeScript implementation and written against the `Connection` trait and Arrow only, so it compiles with no feature and links no engine.
The same module holds pure ports of the semantic model, the verdicts and glossary curation applied in the oracle's order, the term catalog and lexical term resolution, the metric compiler and the grading of the engine evaluation, which send no statement and name tables by their bare name ([ADR 0011](../decisions/0011-semantic-layer-and-engine-evaluation.md)).
The connector interface tells the module which SQL a connection speaks, through `Connection::dialect` and the engine-neutral `SqlDialect`, and the module writes every profiling and overlap statement for that dialect itself, so it still names no engine ([ADR 0012](../decisions/0012-profiling-dialect-layer-and-resource-budget.md)).
It reads at most a row budget from each table, profiles a larger table on a sample with the engine's own sampling where it has one, and marks every statistic exact, sampled or estimated; it reports a table its role may not read and a column it cannot read as observations instead of failing, and reports the foreign keys a source declares as relationships of their own kind, with provenance and an observation time, apart from the inferred ones.
It refuses discovery over more than one source, which is cross-source work and belongs to Phase 8.
The Data Context Graph is the module `graph` of `crates/noetaxis-core`, engine-free apart from its SQLite store behind the off-by-default `graph-store` feature ([ADR 0013](../decisions/0013-data-context-graph-model-and-storage.md), [ADR 0014](../decisions/0014-knowledge-status-and-revision-semantics.md)).
The `.datactx` migration is its module `datactx` and `GraphStore::import_datactx` ([ADR 0015](../decisions/0015-datactx-import-and-portable-graph-export.md)): pure parsers read schema.json, relationships.json, semantic-model.json, verdicts.json and glossary.json from their text, and the store writes them in one transaction as one revision, with tables and columns observed, relationships and the model inferred, verdicts as approved decisions through the store's single approval function and glossary entries as generated terms, every item keeping `importedFrom`, the file it came from and that file's `generatedAt`.
Reading the files stays in the CLI, which opens only those five and writes nothing into the folder; the derived term-embeddings.json, semantic-model.yaml and inspect-summary.md are not imported.
Its module `portable` and `GraphStore::export_portable` and `import_portable` hold a whole graph as one versioned JSON document, [graph-export-format.md](../graph-export-format.md), that round-trips to the same bytes and is imported only into an empty graph.
`crates/noetaxis-core/tests/graph_datactx.rs` and `tests/graph_portable.rs` cover them on the store, among them `each_kind_gets_its_status_and_verdicts_become_decisions`, `an_import_whose_last_step_fails_leaves_the_graph_unchanged` and `a_graph_round_trips_through_its_portable_form`, with the unit tests `graph::datactx::tests::*` and `graph::portable::tests::*`.
Layers are not crates.
In Phase 1 the libnoetaxis layer is the default-feature build of `crates/noetaxis-core`.
The Phase 1 SQLite connector lives in the same crate as a separate module behind the off-by-default `sqlite` feature ([ADR 0002](../decisions/0002-initial-crate-boundaries.md)), so the layer rules hold at module level and a default-feature build links no database engine; the `rust` CI job builds and tests the core with `--no-default-features` to check that.
The core depends on `arrow-array` and `arrow-schema` rather than the `arrow` facade, with the arrow major (60) declared once in `[workspace.dependencies]` ([technology-evaluation.md](technology-evaluation.md), "Implications for Phase 1 and 2", items 2 and 3), and re-exports them as `noetaxis_core::arrow` for the other crate.

### Execution router

Responsibility: the execution router decides where a query or operation runs.
A query against one source runs natively inside that source, in its own SQL dialect.
Local data runs in embedded DuckDB, and cross-source work will run there too from Phase 8.
The router will choose from the capabilities each connector reports.
Bounded results, cancellation and per-query resource controls are enforced by the connectors themselves, and the router will take resource and cost inputs into its decisions.

Must not own: any driver-specific code path, any persistence of workspaces or sessions, any protocol or transport, and any semantic knowledge about the data.
It must not make DuckDB a mandatory gateway for every source (master-prompt.md section 9.2).

Phase: Phase 2.
Its first form exists as the module `route` of `crates/noetaxis-core` ([ADR 0008](../decisions/0008-execution-routing.md)).
It decides from the name and kind of each source alone, with no feature and no I/O: one SQLite database runs on native SQLite, one or more local data files or one DuckDB database file run on embedded DuckDB, and one PostgreSQL source is assigned to native PostgreSQL.
It refuses every other target before anything is opened, a PostgreSQL source with a local file as cross-source execution out of scope until Phase 8.
No other core module uses it and it uses no connector, so the layer rules below hold at module level; the caller maps its decision to a connector.
The CLI prints a decision as `engine:`, `source:` or `sources:`, and `reason:` lines under `noetaxis query --route`, without opening any source.
Its unit tests are `route::tests::*` in `crates/noetaxis-core/src/route.rs`, and `crates/noetaxis-cli/tests/routing.rs` runs it through the CLI.
Bounded batches, cancellation, per-query row limits and statement timeouts already exist on the SQLite, DuckDB and PostgreSQL connectors, and the DuckDB connector also sets its memory limit and thread count explicitly; the `noetaxis query` flags set each of them.
Only router decisions taken from reported capabilities, resource or cost inputs are still to come.

### Connectors

Responsibility: each connector implements the connector interface defined in libnoetaxis for one kind of source.
It opens the source, discovers metadata, runs queries, streams results as Arrow `RecordBatch`es, supports cancellation, applies the per-query limits and reports which capabilities it actually has.
Unsupported capabilities are reported as unsupported, not simulated.
Every connector opens its source read-only and refuses a statement that could write before it runs.

Must not own: routing decisions, cross-source planning, workspace or session state, or any knowledge of the daemon, the protocol or a client.
Connectors do not depend on each other.

Phase: Phase 1 delivers one connector, SQLite, read-only.
It is built on `rusqlite` with `bundled` and opens every database read-only ([technology-evaluation.md](technology-evaluation.md), "Implications for Phase 1 and 2", item 1).
It discovers the schema, runs one read-only statement per query as a lazily stepped Arrow `RecordBatch` stream bounded by `max_batch_rows`, refuses writes before a statement is stepped, cancels through SQLite's interrupt, and reports exactly those capabilities; the rules are in the module documentation of `crates/noetaxis-core/src/sqlite.rs` and in the correction at the end of [ADR 0004](../decisions/0004-connector-strategy-adbc-deferred.md).
Phase 2 adds PostgreSQL, DuckDB and local files.
The DuckDB connector exists behind the off-by-default `duckdb` feature of `noetaxis-core` ([ADR 0007](../decisions/0007-embedded-duckdb.md)).
It reads one or more CSV, Parquet or JSON files together, each as a view named by its file stem, or one DuckDB database file opened read-only, in a session that cannot read any other file, reach the network or load an extension.
It discovers tables and views with their DuckDB types, streams bounded Arrow batches, cancels through DuckDB's interrupt, and refuses writes before a statement is prepared; `crates/noetaxis-core/tests/duckdb.rs` and `tests/duckdb_containment.rs` cover it, among them `discover_lists_database_tables_and_views`, `cancel_interrupts_a_long_query` and `capabilities_match_behavior`.
The PostgreSQL connector exists behind the off-by-default `postgres` feature of `noetaxis-core` ([ADR 0009](../decisions/0009-postgresql-connector.md)), and the CLI enables it.
It connects to one PostgreSQL database over TLS by default, refuses writes in a client-side check and in a read-only transaction, discovers schemas, tables, views and constraints from `pg_catalog`, streams bounded Arrow batches with each listed type mapped exactly or refused, and cancels a running query through the server's cancel token; `crates/noetaxis-core/tests/postgres_*.rs` cover it against a real server, among them `discovery_matches_the_fixture_exactly`, `every_mapped_type_has_its_arrow_type_metadata_and_exact_values` and `a_running_query_is_cancelled_on_the_server_and_the_connection_stays_usable`.
Each of the three connections reports its SQL dialect through `Connection::dialect`, which names no engine crate, and the PostgreSQL connector reports a missing privilege (SQLSTATE 42501) as its own error, `Error::PermissionDenied`, so the intelligence engine can report the table instead of failing ([ADR 0012](../decisions/0012-profiling-dialect-layer-and-resource-budget.md)).
ADBC is deferred, and the connector interface will be shaped so an ADBC-backed connector can implement it later ([ADR 0004](../decisions/0004-connector-strategy-adbc-deferred.md)).

### Daemon (noetaxisd)

Responsibility: `noetaxisd` is the persistent execution host.
It owns workspace and session lifecycle, active executions, database connections, event persistence, artifact storage, device authentication and client communication (master-prompt.md section 13).
It keeps work running when a client disconnects, and states which state is durable, which operations can resume and which must restart ([ADR 0006](../decisions/0006-workspace-session-block-identity.md), [ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md)).
Workspace and session metadata are persisted in SQLite in WAL mode ([ADR 0005](../decisions/0005-sqlite-wal-persistence.md), [ADR 0017](../decisions/0017-workspace-store-and-state-directory.md)).

Must not own: data intelligence, connector code or routing logic, which it consumes from the layers below.
It must not require a GUI on the execution host, and it must not become a prerequisite for embedding libnoetaxis.

Phase: Phase 4, delivered in pull request #34.
It exists as `crates/noetaxis-daemon`, a library and the binary `noetaxisd` ([ADR 0016](../decisions/0016-daemon-crate-boundary-and-process-model.md)), and [docs/guides/operator.md](../guides/operator.md) shows how to run it.

- Lifecycle.
  `noetaxisd run` runs in the foreground on one state directory, which it creates owner-only and locks so that one daemon runs on it ([ADR 0017](../decisions/0017-workspace-store-and-state-directory.md)).
  Its workspace store is one SQLite database in WAL mode with versioned migrations, which records workspaces, sessions, blocks, sources, queries, artifacts and devices, and exactly one sequenced event in the transaction of each state change, under opaque prefixed IDs ([ADR 0018](../decisions/0018-identity-format-and-event-sequence.md)).
  It registers the sources of a workspace, keeps their passwords in a secret backend and never in the store ([ADR 0021](../decisions/0021-credentials-and-secret-storage.md)), and records each discovery in one graph file per source ([ADR 0022](../decisions/0022-workspace-graph-location.md)).
- Executions.
  Its execution host runs each routed read-only query on a blocking thread through the existing router and connectors, within a per-daemon and a per-source limit, and cancels it through the connector's cancel handle.
  A query of an SQL block moves through the states `queued`, `running`, then one of `completed`, `failed`, `cancelled` or `interrupted`, only as the transition table of [ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md) allows, with one event per transition.
- Artifacts.
  A completed query keeps its rows as an Arrow IPC file in the state directory, within per-artifact row and byte caps and a workspace quota, and its record holds the metadata and provenance without any credential ([ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md)).
  A file is written, synced and renamed before its record commits, and deleted only after its deletion commits.
- Recovery.
  At startup, before it serves anything, it records every query left `queued` or `running` as `interrupted` and never runs it again, and removes every artifact file no record names; everything committed before a stop or a `kill -9` stays, with the same IDs and sequence numbers ([ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md)).
  That a committed change survives a host power loss is not verified ([ADR 0017](../decisions/0017-workspace-store-and-state-directory.md)).
- Shutdown.
  On SIGTERM or SIGINT it refuses new work with `shutting_down`, records every live query `interrupted`, kills and reaps every running terminal's process and records the terminal `interrupted` with its final screen, closes each event stream with `going_away` after its committed events, removes its address and token files and exits with status 0.
- Backup, export and restore.
  `noetaxisd backup` writes a consistent copy of the store while a daemon runs, `noetaxisd export` writes the store copy and every artifact file it records to a directory, with no secret, token or graph file, and `noetaxisd restore` fills a new state directory from an export, which a daemon then serves with the same IDs and sequence numbers ([ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md)).
- Agent queries and the query policy.
  Every request of the agent query operation is an agent request, whoever sends it: the daemon decides it with its module `policy` by the workspace's query policy before it writes anything, then creates an SQL block and queues its query in one keyed write and runs it through the same execution path and read-only check as every other query ([ADR 0034](../decisions/0034-agent-request-identification-and-attribution.md), [ADR 0037](../decisions/0037-query-policy-engine.md)).
  The policy caps the rows and bytes the artifact keeps, and denies a statement past its timeout and a source outside the allowed set, with finite defaults; `noetaxisd workspace policy` sets it on the store, and the protocol only reads it.
  The daemon records with the query, each of its events, its artifact and its Table block an attribution naming the principal it authenticated, the workspace, the session and the client label marked as reported by the client, and the artifact's provenance names the agent, the session and the producing query ([ADR 0035](../decisions/0035-artifact-provenance.md)).
- Devices.
  `noetaxisd device token` issues a single-use enrollment token, `device list` lists the enrolled devices and `device revoke` revokes one; the store keeps only the SHA-256 digests of tokens and device secrets, and a revoked device's event streams close and its next request is refused ([ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md)).
- Terminal blocks.
  The daemon runs a terminal block's process on a pseudo-terminal of its own with its module `terminal`, with only the environment variables the creation names and `TERM`, and keeps it running whether or not a client is attached ([ADR 0040](../decisions/0040-persistent-terminal-blocks.md)).
  Every output byte has an offset; every client following the output gets the same bytes at the same offsets, and a snapshot is a cell grid of the exact current screen with the offset it reflects, so a client that attaches later follows from it with no gap and no duplicate.
  The history is capped in bytes with the drop recorded, the screen is persisted in the state directory at most every 500 ms, and a restart records every running terminal `interrupted` once and starts nothing, as ADR 0024 decided for queries.
  Creating, typing, resizing and signalling from an enrolled device need the device's terminal input grant, decided by the module `policy` at each request ([ADR 0039](../decisions/0039-policy-and-approvals.md)), and terminal output never becomes an event, a query, an artifact or a block.
- Agent blocks and the Claude Code adapter.
  The daemon's module `agent` runs the Claude Code of its own setting headless for an Agent block, one process per turn, with fixed arguments: print mode, stream-json input and output, a run-local MCP configuration in the state directory that names `noetaxis mcp` bound to the block, `--strict-mcp-config`, `--permission-mode manual`, the permission prompt tool of that server and, after the first turn, `--resume` with the recorded session ID ([ADR 0041](../decisions/0041-claude-code-adapter.md)).
  It gives the process an allowlisted environment, never a credential, never a flag that skips Claude Code's permission checks, and never reads or writes Claude Code's own configuration.
  Claude Code's messages, tool calls and results, session ID and turn results become a bounded, append-only transcript in the store and events every attached client sees; each tool Claude Code asks about is allowed by the workspace's Claude Code allow list or waits for a person's approval, from the local owner or an enrolled device, and the approval timeout denies.
  A graceful stop kills each running turn's process and records the block `interrupted`, and a restart records a block a killed daemon left running `interrupted` once and starts nothing, as ADR 0024 decided for queries; only a client's message or resume starts Claude Code again.

The session protocol's operations live in its module `service`, which knows no transport, and its module `transport` is the only code that knows the HTTP and WebSocket crates and calls into the service ([ADR 0019](../decisions/0019-local-transport-and-local-authentication.md)).
[docs/performance/phase-4-baseline.md](../performance/phase-4-baseline.md) records its startup time, idle memory, binary size and added query latency on one machine as a baseline.
[docs/performance/phase-5-baseline.md](../performance/phase-5-baseline.md) records, with the same `scripts/perf-baseline.sh`, the latency of a query through the `execute_query` MCP tool, the echo latency and the snapshot size and time of a terminal block, the idle memory with one terminal and one Agent block, and the binary sizes of `noetaxisd` and `noetaxis`, also as a baseline.

### Protocol

Responsibility: the Noetaxis session protocol is the versioned contract between clients and the daemon.
It carries workspace and session discovery, attach and detach, snapshots plus event replay with sequence numbers, query execution and cancellation, and artifact retrieval (master-prompt.md section 14).
Tabular data travels separately from control messages.

Must not own: workspace business logic, which stays in the daemon, and any secret or large result set inside an event payload.
It must not depend on the daemon's internals, so a client library can be built from the protocol alone.

Phase: Phase 4.
Version 1 exists, specified with examples in [docs/protocol/v1.md](../protocol/v1.md).
Its wire types are the crate `crates/noetaxis-protocol`, serde types and pure functions that depend on no other crate of the workspace and on no runtime, server or store crate: version negotiation, structured errors with stable codes, the records and request and response bodies, idempotency keys, the event envelope and the stream messages with their close codes, and the local discovery contract.
A reader ignores fields it does not know and skips event and message types it does not know; `crates/noetaxis-protocol/tests/doc_examples.rs` parses every example of `docs/protocol/` as its protocol type, and the unit tests of the crate cover negotiation and the compatibility rules.

`noetaxisd run` serves it on a loopback TCP address, with a port the operating system chooses unless `--listen` sets one and any non-loopback address refused, and prints its address in its readiness line ([ADR 0019](../decisions/0019-local-transport-and-local-authentication.md)).
Requests and responses are HTTP/1.1 with JSON bodies, and each followed workspace is a WebSocket on the same listener.
A local client finds the daemon through two owner-only files of the state directory, the address and a random 256-bit token minted by each run, and sends the token as a bearer token on every request and upgrade; the daemon refuses anything else with the structured `unauthenticated` error before any route runs, and never prints the token.
Over it a client lists, shows, creates and renames workspaces, lists, creates and closes sessions, and attaches and detaches as in-memory presence of its connection, which changes no state and records no event.
A snapshot is a workspace with its sessions and blocks read in one store transaction, with the sequence number it reflects, and the event stream replays the events after a cursor and then follows the workspace live, every event read from the committed store, so a client that applies a snapshot and follows from its sequence number gets every later event once and in order ([ADR 0020](../decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md)).
Every mutating request carries an idempotency key, which the store keeps in the transaction of its change, so a retry returns the first response across reconnects and daemon restarts.
The daemon keeps the last `--event-retention` events of each workspace and answers an older cursor with `resnapshot_required`, and it closes a live client that falls `--event-buffer` events behind with the reason `slow_consumer`, which then resumes by replay.

The tests run a real `noetaxisd` over real sockets, each on its own state directory and port: `crates/noetaxis-daemon/tests/protocol.rs` covers negotiation, authentication, the workspace and session operations against the store, attach and detach, idempotency on one connection, across connections and across a restart, and snapshots, among them `negotiation_refuses_an_offer_of_only_unsupported_versions_with_the_supported_ones`, `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it` and `a_key_retried_after_the_daemon_restarts_answers_the_first_response_and_changes_once`.
`crates/noetaxis-daemon/tests/events.rs` covers the event stream, among them `snapshot_then_follow_under_concurrent_writers_receives_every_later_event_once_in_order`, `a_cursor_older_than_retention_is_told_to_resnapshot_and_then_follows_from_a_snapshot`, `a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up` and `every_streamed_event_is_already_stored_and_commits_from_beside_the_daemon_reach_the_stream`.
The minimal client is the `noetaxis daemon` group of subcommands (see [Surfaces](#surfaces)), and `crates/noetaxis-cli/tests/daemon_client.rs` drives the built `noetaxis` against a real `noetaxisd`, among them `follow_prints_live_events_and_replays_from_a_cursor_after_a_restart_each_once`, with the unit test `daemon_client::tests::the_cursor_drops_every_event_whose_sequence_number_is_not_greater` for duplicate suppression by sequence number.
A client registers, lists, shows, discovers and removes the sources of a workspace, creates SQL blocks in a session, executes a block as a query, shows the query's state and cancels it, and the query's `query.*` events reach the stream like every other event ([ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md)).
For a discovered source it also reads, without changing anything or recording an event, the schema with declared types and foreign keys, the semantic model, the lexical resolution of a business term, the validation of a statement by its route and the connector's read-only check without running it, and the verified knowledge, the items the source declares or a decision approved; these five operations, added to version 1 as compatible additions, are what the MCP server's discovery tools use ([ADR 0030](../decisions/0030-protocol-read-operations-for-discovery.md)).
A client also runs an agent query, `POST /v1/sessions/{session_id}/agent-queries`, which creates an SQL block and its query in one keyed write under the workspace's query policy and records the daemon's attribution on the query, its events and its artifact, and reads that policy from `/v1/workspaces/{workspace_id}/query-policy`; both, the `attribution` and `provenance` fields and the `policy_denied` code were added to version 1 as compatible additions ([ADR 0036](../decisions/0036-agent-query-operation-is-additive-to-protocol-version-1.md)).
Tabular data never travels in an event or a JSON body: a completed query's result is an artifact whose metadata a client reads as JSON and whose rows it reads by pages from `/v1/artifacts/{artifact_id}/page`, each page an Arrow IPC stream of content type `application/vnd.apache.arrow.stream` whose first message is the schema ([ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md)).
With `--remote-listen`, `noetaxisd run` also serves the same protocol on a remote listener on any address, over TLS only, with a self-signed certificate whose SHA-256 fingerprint the client pins ([ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md)).
A device enrolls there once with the single-use token of the payload `noetaxisd device token` prints, gets a device ID and secret, and sends them as `Authorization: Device <ID>.<SECRET>` on every later request and upgrade; the local token is never accepted there, and a revoked device's event streams close with `device_revoked` (4005).
A client creates terminal blocks in a session, shows them, takes snapshots of their screens, sends them input, resizes and signals them, and follows each one's output on a WebSocket of its own, `GET /v1/terminals/{terminal_id}/output`, as binary frames each led by its 8-byte output offset; these seven operations, three event types and four error codes were added to version 1 as compatible additions ([ADR 0040](../decisions/0040-persistent-terminal-blocks.md)).
A client creates Agent blocks in a session, sends them messages, resumes them, shows them and reads their transcripts by pages, and the MCP server of a block asks the daemon for each tool permission; these six operations, five event types, five error codes and the approval action `claude_code_tool` were added to version 1 the same way ([ADR 0041](../decisions/0041-claude-code-adapter.md)).
`crates/noetaxis-daemon/tests/queries.rs`, `tests/artifacts.rs`, `tests/remote.rs`, `tests/remote_revocation.rs`, `tests/terminals.rs`, `tests/terminals_remote.rs`, `tests/terminals_recovery.rs`, `tests/agents.rs`, `tests/agents_recovery.rs` and `tests/agent_replay.rs` cover these against a real `noetaxisd`, and `crates/noetaxis-protocol/tests/doc_completeness.rs` checks that [docs/protocol/v1.md](../protocol/v1.md) names every error code, event type, close code, stream message type and path the crate defines.

### Clients

Responsibility: the native clients will present workspaces, sessions, agent conversations, queries, tables, charts and approvals to a person.
A client will attach to a session the daemon owns, and a second client will be able to reattach to the same session.

Must not own: execution state, database connections, credentials for data sources, or any engine code.
A client will reach the engine only through the protocol and the daemon.

Phase: Phase 6 for the native macOS client, Phase 7 for the iOS and iPadOS clients.
No native client exists yet.
Until one does, the `noetaxis daemon` subcommands of the CLI (see [Surfaces](#surfaces)) are the client that attaches to a session, and a second invocation, local or as an enrolled device, reattaches to it; they hold no execution state and reach the engine only through the protocol and the daemon, as a native client will.
Because clients reach the engine through the daemon, running libnoetaxis on iOS is not a client requirement.
Whether its planned dependencies build for iOS is not verified: the evaluation marks iOS as not verified for arrow-rs and for `bundled` rusqlite ([technology-evaluation.md](technology-evaluation.md), sections 1 and 4).

### Surfaces

The `noetaxis` CLI and the MCP server are surfaces, not layers.
They consume libnoetaxis and the layers built on it, and no layer depends on them.
The `noetaxis` CLI is a Phase 1 surface: `noetaxis schema` discovers a SQLite schema and `noetaxis query` runs a read-only query end to end, refusing writes ([ROADMAP.md](../../ROADMAP.md), Phase 1 deliverables).
In Phase 2 it detects whether each argument is a SQLite database, a DuckDB database file, a CSV, Parquet or JSON file or a PostgreSQL URL, asks the execution router which engine runs the command, and prints that decision without running the query under `query --route`.
Its `query` command sets the per-query limits from five flags and exits with status 3 when the row limit cut the result off and 4 when the statement timeout stopped the query.
In Phase 3 it prints what the intelligence engine derives, with `profile`, `discover`, `model`, `resolve` and `metric`, and grades it with `eval engine`; it stores nothing except in a graph file named with `--graph <FILE>`.
`discover --graph` records a run into a graph file, and `graph show`, `graph accept` and `graph reject` read and decide on it.
`graph import-datactx` imports a `.datactx` folder into a graph file, and `graph export` and `graph import` carry a graph out of its file and back in its portable form; each reads and checks all its input before the graph file is opened or created, and exits 1 with one `error:` line and the graph unchanged on any error.
`crates/noetaxis-cli/tests/graph_import.rs` runs the three commands on hand-written folders and documents, among them `an_import_gives_each_kind_its_status_and_records_the_verdicts_with_provenance`, `a_truncated_glossary_after_valid_files_leaves_the_graph_unchanged` and `an_imported_graph_with_two_revisions_and_its_decision_history_round_trips`, and `crates/noetaxis-cli/tests/querypad_import.rs` imports the folders the oracle's own `inspect` wrote for `fixtures/data`, `evals/dataset` and `evals/dataset-hard` and checks the result against them.
`profile` and `discover` work on every source the router accepts, take the row budget from `--row-budget`, and print the exactness of every statistic, the observations of the run, and the kind, provenance and observation time of every relationship.
It reaches the connectors only through the `Connector` and `Connection` traits.
In Phase 4 it gains the `noetaxis daemon` group of subcommands, the minimal client of a running `noetaxisd`, talking to the daemon over the session protocol only, through the `noetaxis-protocol` crate and a client transport, never through the daemon crate ([ADR 0016](../decisions/0016-daemon-crate-boundary-and-process-model.md), [ADR 0019](../decisions/0019-local-transport-and-local-authentication.md)).
Its groups are `workspace` (`list`, `show`, `create`, `rename`), `session` (`list`, `create`, `close`), `source` (`register`, `list`, `show`, `remove`, `discover`), `block` (`create-sql`), `query` (`run`, `show`, `cancel`) and `artifact` (`show`, `page`, `delete`), and its other commands are `attach`, which attaches to a session, prints the workspace snapshot and detaches, `snapshot`, which prints a snapshot with its sequence number, `follow`, which follows a workspace's events from a cursor given with `--after`, and `enroll`, which enrolls the machine as a device of a daemon on another machine.
It finds a local daemon through the state directory given with `--state-dir`, and with `--device` it talks to the remote listener of a daemon on another machine as an enrolled device, over TLS pinned to the certificate fingerprint of its credential file ([ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md)).
`crates/noetaxis-cli/tests/daemon_client.rs`, `tests/daemon_source.rs`, `tests/daemon_query.rs`, `tests/daemon_remote.rs` and `tests/daemon_slice.rs` drive the built `noetaxis` against a real `noetaxisd`.
The MCP server is a Phase 5 surface, and it exists as the subcommand `noetaxis mcp`, the module `mcp` of the CLI ([ADR 0027](../decisions/0027-phase-5-crate-boundary.md), [ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md)).
An external agent launches it as a child process and speaks MCP on its stdin and stdout, on the `rmcp` SDK; it does not serve Streamable HTTP.
It is bound to one workspace and one open session of a running `noetaxisd`, which it reaches only through the `noetaxis-protocol` crate and the same client as `noetaxis daemon`, as a local client or as an enrolled device, so every tool call passes the daemon's authentication; the identity of a connection is the principal the daemon authenticates with that workspace and session, not the name the agent reports ([ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md)).
Its nine discovery tools only read: they list sources, describe the schema and a table, list relationships, read the semantic model and its metrics, resolve a business term, validate SQL by its route and the connector's read-only check without running it, and retrieve verified knowledge, the `declared` and `approved` items of a source's graph ([ADR 0033](../decisions/0033-mcp-read-tools-and-output-bounds.md), [docs/mcp/](../mcp/README.md)).
They answer from five read operations of session protocol version 1 that the daemon serves from each source's graph file, or, for validation, by opening the source as a query would ([ADR 0030](../decisions/0030-protocol-read-operations-for-discovery.md)); no tool opens a source or a graph file itself.
Its two query tools do more than read: `execute_query` sends one agent query with the idempotency key the agent gives, so the daemon records its SQL block, query, artifact and Table block in the workspace, attributed to the principal it authenticated and decided by the workspace's query policy, and answers a bounded preview of the rows; `inspect_artifact` reads a bounded page of an artifact of the workspace ([ADR 0038](../decisions/0038-mcp-query-tools.md)).
The server applies no policy of its own, so a client that sends the agent query operation directly gets the same decision, and no tool writes the policy.
Bound to an Agent block with `--agent-block`, as the daemon's run-local MCP configuration launches it for Claude Code, it also declares `permission_prompt`, the tool Claude Code asks before it uses a tool, which sends the request to the daemon and answers allow only for a tool on the allow list or after a person's approval, and its queries name the block as their artifact's origin ([ADR 0041](../decisions/0041-claude-code-adapter.md)).
Every result is bounded by an items cap and a bytes cap and carries `truncated`, and every failure is a tool result with `isError: true` and a stable code.
`crates/noetaxis-cli/tests/daemon_mcp.rs`, `tests/daemon_mcp_query.rs`, `tests/daemon_mcp_remote.rs`, `tests/daemon_mcp_marker.rs` and `tests/daemon_mcp_docs.rs` drive the built `noetaxis mcp` from a scripted `rmcp` client against a real `noetaxisd`, `crates/noetaxis-daemon/tests/discovery_reads.rs` covers the read operations, and `crates/noetaxis-daemon/tests/agent_queries.rs` and `tests/agent_policy.rs` the agent query operation and its policy without the MCP server.
The initial vertical slice routes an agent's MCP queries through the daemon (master-prompt.md section 28), and `crates/noetaxis-cli/tests/daemon_slice.rs` runs all 18 of its steps, a scripted MCP client being the agent of steps 9 and 10.

## Dependency direction

Allowed edges, from a dependent to what it may depend on:

| Layer | May depend on |
|---|---|
| libnoetaxis | No other Noetaxis layer; only narrow general-purpose crates such as `arrow-array` and `arrow-schema` |
| Connectors | libnoetaxis (types, connector interface, Arrow interfaces) and the one driver library each connector wraps |
| Execution router | libnoetaxis, and connectors through the connector interface and the capabilities they report |
| Daemon (`noetaxisd`) | libnoetaxis, the execution router, connectors, the protocol |
| Protocol | The public types of libnoetaxis it serializes (identifiers, Arrow schemas), nothing else |
| Clients | The protocol only |
| Surfaces (CLI, MCP server) | libnoetaxis, the execution router and connectors when embedded; the protocol when talking to the daemon, which is the only way the MCP server reaches data |

In the Phase 4 workspace these edges are crate dependencies.
`noetaxis-daemon` depends on `noetaxis-core`, which holds libnoetaxis, the router and the connectors, and on `noetaxis-protocol`.
`noetaxis-protocol` depends on no other crate of the workspace, only on `serde`, `serde_json` and `thiserror`, so it uses none of the libnoetaxis types the table allows it.
The CLI's `daemon` client and its MCP server depend on `noetaxis-protocol` and a client transport, never on `noetaxis-daemon`, and neither the core nor the protocol crate depends on the daemon or on `rmcp`; `crates/noetaxis-cli/tests/mcp_boundary.rs` fails if either edge ever appears.

Forbidden edges:

- libnoetaxis must not depend on the daemon, the protocol, any client, any UI framework or terminal emulator, a specific database engine or driver, a specific LLM provider, or a specific cloud provider (master-prompt.md section 4.1).
- libnoetaxis must not depend on the execution router or on any connector; they depend on its interfaces, not the reverse.
- libnoetaxis must stay embeddable without the daemon: nothing in it may assume a running `noetaxisd`.
- Connectors must not depend on the execution router, the daemon, the protocol, a client, or another connector.
- The execution router must not depend on the daemon, the protocol or a client.
- The protocol must not depend on the daemon's internals or on any client.
- Clients must not depend on libnoetaxis, except through the types the protocol re-exports, nor on the execution router, connectors or the daemon's internals; they reach the engine only through the protocol and the daemon.
- No layer may depend on a surface: the CLI and the MCP server consume the core and are never depended on by it.
- No Rust layer may call the TypeScript implementation at run time; it is measured against, not linked ([ROADMAP.md](../../ROADMAP.md), "Direction change").

## Crates

The Cargo workspace contains four crates, beside the TypeScript implementation: neither Phase 2 nor Phase 3 added one, and Phase 4 adds the daemon and the protocol crates:

- `crates/noetaxis-core`, the library.
  Its default build links no database engine.
  Each connector sits behind an off-by-default feature that is the only thing pulling in its engine or driver: `sqlite` (`rusqlite` with `bundled`), `duckdb` (the `duckdb` crate with DuckDB compiled from source) and `postgres` (`tokio-postgres` with rustls and a `tokio` runtime).
  The store of the Data Context Graph sits behind a fourth off-by-default feature, `graph-store`, which pulls in the same `rusqlite` line for the graph file ([ADR 0013](../decisions/0013-data-context-graph-model-and-storage.md)).
  The core types, the execution router, the intelligence engine (profiling, relationship discovery, the semantic model, curation, term resolution, metric compilation and evaluation grading) and the graph model, recording, traversal, `.datactx` mapping and portable form need no feature; [ADR 0010](../decisions/0010-intelligence-engine-boundary.md) records why the intelligence engine is a module of the core and not a crate.
- `crates/noetaxis-cli`, the `noetaxis` binary.
  It enables the core's `sqlite`, `duckdb`, `postgres` and `graph-store` features and has none of its own, and its commands are `schema`, `query`, `profile`, `discover`, `model`, `resolve`, `metric`, `eval engine`, `graph` with `show`, `accept`, `reject`, `import-datactx`, `export` and `import`, `daemon`, the client of `noetaxisd`, and `mcp`, the MCP server on `rmcp`, which both depend on `noetaxis-protocol` and never on `noetaxis-daemon`.
- `crates/noetaxis-daemon`, the library and the `noetaxisd` binary ([ADR 0016](../decisions/0016-daemon-crate-boundary-and-process-model.md)).
  It enables the core's `sqlite`, `duckdb`, `postgres` and `graph-store` features, the same four as the CLI, `graph-store` for the graph file of each registered source ([ADR 0022](../decisions/0022-workspace-graph-location.md)), and has none of its own.
  It holds the async runtime, the workspace store, the HTTP, WebSocket and TLS crates of its two listeners, the secret backends, the PTY host with its libghostty-vt terminal and the Claude Code adapter ([ADR 0027](../decisions/0027-phase-5-crate-boundary.md), [ADR 0028](../decisions/0028-pty-host-and-terminal-emulation.md), [ADR 0041](../decisions/0041-claude-code-adapter.md)), which never reach the core.
- `crates/noetaxis-protocol`, the wire types of the session protocol, which depend on no other crate of the workspace and on no runtime, transport, server or store crate.

There are no placeholder crates.
The long-term crate layout in master-prompt.md section 23 is a target, not a list to create up front; a crate is split out only when isolation, compilation, reuse, ownership or dependency management justifies it.
The crate boundaries are recorded in [ADR 0002](../decisions/0002-initial-crate-boundaries.md).

## Decisions

The accepted decisions are indexed in [docs/decisions/README.md](../decisions/README.md).

The MCP SDK, `rmcp` pinned to one minor, and the stdio transport of the MCP server are decided in [ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md).
How the daemon runs Claude Code headless, the flags it passes with their sources, and the permission mechanism are decided in [ADR 0041](../decisions/0041-claude-code-adapter.md).

Future decisions, not made here:

- Terminal rendering in the native clients; the PTY host and its terminal emulation on the execution host are decided in [ADR 0028](../decisions/0028-pty-host-and-terminal-emulation.md), and the terminal blocks the clients will render in [ADR 0040](../decisions/0040-persistent-terminal-blocks.md).
- Whether DataFusion is ever adopted as an execution backend.

[technology-evaluation.md](technology-evaluation.md), "Implications for Phase 1 and 2", records the evidence each of these will start from.
