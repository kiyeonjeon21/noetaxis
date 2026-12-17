# ADR 0005: SQLite in WAL mode for workspace metadata

Status: Accepted (2026-12-15)

Note (2026-12-17): [ADR 0017](0017-workspace-store-and-state-directory.md) implements this store and records, in its "Results" section, the test and outcome of each WAL property listed here; host power loss remains not verified.

Note (2026-12-18): Phase 4 validated this decision.
The workspace store of [ADR 0017](0017-workspace-store-and-state-directory.md) is SQLite in WAL mode with `synchronous=FULL`, numbered migrations recorded in the database and one writer connection per process.
The tests in ADR 0017's "Results" pass for a reader during a write burst, a commit surviving `kill -9` of `noetaxisd`, an interrupted write leaving the last committed state, bounded WAL growth, and an online backup that restores.
Result artifacts stay outside the database as Arrow IPC files ([ADR 0023](0023-artifact-storage-and-portable-export.md)).
That a committed transaction survives a host power loss stays not verified, on macOS and on Linux.

## Context

The persistent workspace is the product: workspaces, sessions, blocks, events, queries, execution states, artifact references, approvals and knowledge revisions all have to outlive a client connection, and many of them a daemon restart (ADR 0006).
The master prompt asks to evaluate SQLite in WAL mode for local transactional metadata and state, to keep large analytical artifacts outside the metadata database, to consider Arrow IPC and Parquet for tabular artifacts, to maintain explicit migrations and crash-safe state transitions, and to avoid mandatory PostgreSQL, Redis, Kafka or other distributed infrastructure for a single-host deployment.
`ROADMAP.md` places workspaces, sessions, events and replay in Phase 4, "Persistent daemon and session protocol"; Phase 1 has no persistence deliverable.
The TypeScript oracle persists nothing between runs except the JSON and YAML files under `.datactx/` ([audit.md](../migration/audit.md) section 6), each written whole and overwritten whole, with no merge and no transaction ([datactx-format.md](../migration/datactx-format.md) "File overview").
On the dependency side, the workspace will already link SQLite through `rusqlite` with `bundled` (SQLite 3.55.0) for the Phase 1 connector, and `libsqlite3-sys` declares `links = "sqlite3"`, so only one SQLite library can be linked in a build ([technology-evaluation.md](../architecture/technology-evaluation.md) section 4).
The evaluation contains nothing about WAL semantics: concurrency, crash safety and durability of SQLite in WAL mode are not verified by any document in this repository.

## Alternatives

### Plain files, as `.datactx/` does today

Each entity would be a JSON file written whole.
This is simple and inspectable, but it gives no transactions across files and no atomic state transitions, and the oracle's whole-file overwrite is exactly the behavior the master prompt's crash-safe transitions requirement rules out.

### An embedded key-value store

A Rust key-value store would avoid SQL and a C dependency.
No such store was evaluated in [technology-evaluation.md](../architecture/technology-evaluation.md), it would add a second storage engine next to the SQLite the Phase 1 connector will already link, and relational queries over sessions, blocks and events would have to be built by hand.

### A server database such as PostgreSQL

This would give mature concurrency and durability, but a mandatory database server for a local single-host deployment is what the master prompt rules out.

### SQLite in its default rollback-journal mode

This keeps SQLite but not WAL.
Whether rollback-journal mode serves the daemon's read and write pattern as well as WAL does is not verified; WAL is chosen as the starting point to validate, and the journal mode stays a setting Phase 4 can change.

### SQLite in WAL mode, with large artifacts outside

This is the chosen option.

## Choice

SQLite in WAL mode is the chosen store for local transactional metadata and workspace state on the execution host: workspaces, sessions, blocks, events, queries, execution states, artifact references, device registrations and approval records.
Large tabular artifacts stay outside the metadata database, as files referenced from it; Arrow IPC and Parquet are the candidate formats the master prompt names, and the choice between them is left to Phase 4.
The store will use the same `rusqlite` and `libsqlite3-sys` line as the Phase 1 connector (ADR 0004), so the workspace links one SQLite.
Schema changes will go through explicit, versioned migrations.
It will be implemented in Phase 4 together with the daemon, per `ROADMAP.md`, not in Phase 1.
This ADR fixes the direction only; the schema, the migration mechanism and the artifact file layout are Phase 4 design work.
That WAL mode gives this store the concurrency and durability it needs is not verified, and is stated below as intent to validate.

The properties expected from WAL mode are design intent that Phase 4 must validate, not verified facts:

- That readers can proceed while one writer commits, so that clients reading workspace state do not block event persistence: not verified.
- That a committed transaction survives a daemon crash and a host power loss under the synchronous setting Phase 4 chooses: not verified.
- That an interrupted write leaves the database in its last committed state, which is what crash-safe state transitions rely on: not verified.

## Trade-offs

One SQLite for both the connector and the metadata store keeps a single C dependency and one `libsqlite3-sys` line, but it ties the store to whatever SQLite version the connector's `bundled` feature pins.
SQLite keeps the store embedded, with no server process to run or secure.
The expected cost is a single-writer model; that WAL mode allows one writer at a time, and whether that fits the daemon's write pattern, are not verified and are left to Phase 4.
Keeping large artifacts outside means two places to keep consistent: a metadata row can point at a file that a crash left incomplete, so artifact writes need their own atomic finish (for example write then rename) that Phase 4 will define.
Choosing a relational store now commits Phase 4 to schema migrations from the first release.

## Limitations

Nothing in this ADR is validated yet, and every WAL property above is not verified.
Phase 4 must validate at least:

- Read and write concurrency in WAL mode under the daemon's real access pattern, including long reads during event bursts (not verified).
- Durability of committed transactions across daemon crash, daemon restart and host restart, for the chosen synchronous setting (not verified).
- Behavior of the WAL file over long uptimes, including its growth and how it is folded back into the database (not verified).
- That the database lives on a local filesystem, and how WAL mode behaves if it does not (not verified).
- That the `bundled` SQLite 3.55.0 supports WAL mode on every target host (not verified).
- Backup, restore and portable workspace export while the daemon is running.
- That splitting large artifacts out of the database keeps metadata and files consistent after a crash.

## Reversibility

Before Phase 4 ships, this choice costs nothing to change, because no code or data exists.
After it ships, falling back from WAL to rollback-journal mode is expected to be a configuration change rather than a data migration; that expectation is not verified.
Replacing SQLite with another store would require a migration of every existing workspace, and becomes more expensive with each release.
Keeping artifacts outside the database makes that migration smaller, because the bulk of the data is not in the store.

## Evidence

- [master-prompt.md](../master-prompt.md) section 22 "Persistence Architecture": evaluate SQLite in WAL mode, the candidate persisted entities, large artifacts outside the metadata database, Arrow IPC and Parquet for tabular artifacts, explicit migrations, crash-safe transitions, and no mandatory server infrastructure.
- [master-prompt.md](../master-prompt.md) section 13 "Execution Host and Daemon": persist completed operations and meaningful state transitions, and support recovery.
- [ROADMAP.md](../../ROADMAP.md) "Phases": persistent daemon, workspaces, sessions, events and replay are Phase 4.
- [audit.md](../migration/audit.md) section 6 "DuckDB dependency points and execution assumptions": the TypeScript oracle persists nothing between runs except `.datactx/` files.
- [datactx-format.md](../migration/datactx-format.md) "File overview": every writer overwrites its file whole, with no merge.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 4 "SQLite: rusqlite vs sqlx": `rusqlite` 0.44.0 with `bundled` SQLite 3.55.0, and `libsqlite3-sys` declares `links = "sqlite3"`; the evaluation records nothing about WAL, so every WAL property here is not verified.
