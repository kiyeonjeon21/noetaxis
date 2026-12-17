# ADR 0022: Workspace graph location

Status: Accepted (2026-12-17); amends [ADR 0013](0013-data-context-graph-model-and-storage.md)

## Context

[ADR 0013](0013-data-context-graph-model-and-storage.md) made the Data Context Graph a SQLite file of its own, with its own schema version, bound to the one source of its first recording run, at a path the user names on every command (`noetaxis discover --graph <FILE>`, `noetaxis graph ... --graph <FILE>`).
It left open whether Phase 4 keeps that file as a separate file the workspace refers to, imports it into the workspace store, or replaces it.
[ADR 0017](0017-workspace-store-and-state-directory.md) gave the daemon its workspace store, `store.sqlite3`, in an owner-only state directory, and [ADR 0016](0016-daemon-crate-boundary-and-process-model.md) left the core's `graph-store` feature off in the daemon, since nothing in it used the graph.

The source registry milestone lets a client register several sources in one workspace and discover each through the daemon.
What discovery finds has to be recorded in the workspace's graph, survive a restart, and be read back through the protocol, without a client naming a file.
This record decides where that graph lives, how several sources of one workspace are held, how the graph is read back, how a recorded revision relates to the store's `source.discovered` event, and what removing a source does to its graph.

The code is `crates/noetaxis-daemon/src/service/sources.rs` (its module documentation, "Graphs"), `src/state_dir.rs` and migration step 3 of `src/store/migrations.rs`; the wire form is in "Sources" of [docs/protocol/v1.md](../protocol/v1.md).

## Alternatives

### Where the graph lives

- **Tables in the workspace store, added by a migration step.**
  The store would need a second implementation of the graph's nodes, edges, revisions, decisions and conflicts beside `graph::store`, with its own migrations, and the two would drift.
  Every revision is a full snapshot of every node and edge with its profile facts (ADR 0013, "One revision"), so the store, its WAL and every backup would grow with each discovery, and a discovery would hold the store's single writer while it wrote that snapshot.
  Rejected.
- **One graph file per workspace, holding every source.**
  A graph file is bound to one source, and a run over another source is refused (ADR 0013, "Source binding"); holding several would change the graph file's schema and its binding rule, which the CLI relies on.
  Rejected.
- **One graph file per source, in the state directory, written by the core's `GraphStore` unchanged.**
  The graph keeps one implementation, its migrations and its binding rule, a source's revisions never mix with another's, and the store stays small.
  This is the chosen option.

### How the graph is read back

- **Graph operations over the protocol, mirroring `graph show`, `accept` and `reject`.**
  Curation through the daemon is a later milestone; adding it now would fix a wire form for decisions before anything uses it.
  Rejected for this milestone.
- **The latest revision of the source's graph in the answer to showing the source.**
  A client reads what discovery recorded with the request it already makes for the source.
  This is the chosen option.

### The order of the graph revision and the store event

- **Commit the `source.discovered` event first, then record the revision.**
  A crash between the two would announce a revision that never exists, and a client following the workspace could not read what the event names.
  Rejected.
- **Record the revision first, then commit the event and the idempotency key in one store transaction.**
  Every event names a revision that exists; a crash between the two leaves a revision no event names, which a later discovery supersedes.
  This is the chosen option.

## Choice

### One graph file per source

Each registered source has its own graph file, `<state-dir>/graphs/<SOURCE_ID>.sqlite3` (`state_dir::GRAPHS_DIR`), a graph file of ADR 0013 in WAL mode with its `-wal` and `-shm` files beside it.
The `graphs` directory is created 0700 when the daemon starts, and a graph file is created 0600 before `GraphStore::create_or_open` opens it, at the first discovery of its source.
A source that was never discovered has no graph file.

The store keeps no graph rows: migration step 3 adds only the `sources` table, and the `source.discovered` event carries the recorded revision number and the counts of tables and relationships.
The graph file is bound, as ADR 0013 binds every graph file, to the `SourceId` the connector gives the session, which for a source of the daemon is its registered name; a source's name never changes, so its discoveries never conflict with the binding.

### Several sources of one workspace

Each source is discovered in its own session and recorded in its own file, so sources never overwrite or mix with each other, and two workspaces with a source of the same name have two files.
A `csv`, `parquet` or `json` source whose location is a directory is one session over every file of that extension directly inside it, sorted by name, so the relationships between those files, such as `payments.user_id->users.id`, are found and recorded in that source's graph.
Relationships between two registered sources are not discovered: cross-source discovery belongs to Phase 8 ([ADR 0012](0012-profiling-dialect-layer-and-resource-budget.md)).

### Discovery

`POST /v1/sources/{source_id}/discover` runs under a lock of its source, which removal also takes:

1. A known idempotency key is answered with its stored response, and nothing is recorded.
2. The source is read from the store; a removed or unknown one is refused with `unknown_source`.
3. On a blocking thread, the credential is resolved ([ADR 0021](0021-credentials-and-secret-storage.md)), the source is opened read-only through the router, its tables are discovered in the order `noetaxis discover` uses, and `GraphStore::record_discovery` records them as the next revision of the graph file, with the default query options and row budget and the current time.
4. The keyed store write commits the `source.discovered` event and the key in one transaction.

A discovery refused before its revision is recorded records nothing: an unknown source, a credential that cannot be read (`secret_unavailable`), a source that cannot be opened (`source_unavailable`) or a discovery that fails (`discovery_failed`).

The revision commits in step 3 before the event commits in step 4, which is the crash window of this order: when the daemon stops between them, or the store write fails, the graph file holds a revision that no event names and no key answers.
Its source is unchanged; the next discovery, also a retry of the same request, records the next revision, so the revision numbers that events name can skip one.
Showing the source reads the latest revision whatever event named it.
The lock and the key lookup before step 3 keep a retry of a committed request from recording a second revision, also across a restart, since the key is in the store.

### The read path

`GET /v1/sources/{source_id}` answers the source with `graph`, the `SourceGraph` of the latest revision of its graph file: the revision number, its tables with their schema and name, and its relationships with their key, endpoints, kind, status and confidence; `graph` is `null` before the first discovery.
`noetaxis daemon source show <SOURCE_ID>` prints it.
After a restart on the same state directory the same request reads the same file, so the graph reads back unchanged.
The file is a graph file of ADR 0013, so the core's `GraphStore::open_existing` reads it like any other; curating it beside a running daemon is not supported in this milestone.

### Removal and the startup sweep

Removing a source commits its removal and its `source.removed` event first, then deletes its stored secret (ADR 0021) and its graph file with the `-wal` and `-shm` files beside it.
A failed delete is logged as a warning, and the removal still stands.
A crash between the commit and the deletes leaves files of a source that no longer exists.
When the daemon starts, before it serves any request, it deletes every graph file and sidecar in `graphs/` whose name is a source ID followed by `.sqlite3`, `.sqlite3-wal` or `.sqlite3-shm` and whose source is in no workspace of the store; any other file there is left alone.

### Backups

`noetaxisd backup` copies the store only, so a backup holds the sources and their events but not their graph files.
A daemon started on a restored store shows `graph` as `null` for a source whose graph file is not in its state directory, and that source's next discovery starts a new file at revision 1.
A portable export of a workspace with its graph files is a later milestone.

### The daemon's `graph-store` feature

The daemon now enables the core's `graph-store` feature beside `sqlite`, `duckdb` and `postgres`, which amends ADR 0016's "not `graph-store`, which nothing in it uses".
Its core features are then the CLI's, so the workspace builds the core once, with one SQLite through the one `rusqlite` pin and no second `libduckdb-sys` build unit, and `cargo test -p noetaxis-daemon` builds the core with the same four features as the workspace commands.
The daemon calls the graph only through the public API of `graph::store`; no `rusqlite` type of the graph store appears in the daemon.

### The CLI is unchanged

`noetaxis discover --graph <FILE>` and the `graph` commands keep their paths, outputs and exit statuses: the user still names the graph file, there is still no default location, and the CLI never reads or writes the daemon's `graphs` directory.
Their tests, `crates/noetaxis-cli/tests/graph.rs`, `graph_import.rs` and `discover.rs`, are unchanged by this milestone.

## Trade-offs

A file per source costs one more file, with its WAL sidecars, per discovered source, and a workspace's graph is spread over several files that no one transaction covers; in exchange, the graph keeps its one implementation and its binding rule, and the store and its backups stay small.
Recording the revision before the event costs a revision no event names after a crash, in exchange for every event naming a revision that exists.
Answering the latest revision in `show` costs a client the earlier revisions and the decisions, which only the file holds, in exchange for no new wire form before curation through the daemon exists.

## Limitations

- A backup does not hold the graph files, so restoring one loses the recorded revisions until the next discovery.
- A crash between a revision and its event leaves that revision in the file without an event, and the revision numbers of later events skip it.
- Only the latest revision's tables and relationships are readable through the protocol; earlier revisions, decisions, conflicts and the semantic model stay in the file.
- No graph spans two sources: each source's graph is discovered on its own.
- Removing a source deletes its graph; nothing keeps the graph of a removed source.

## Reversibility

The graph location is internal to the daemon: the protocol names sources, not files.
Moving the graph into the store later would be a new migration step that imports each file through `GraphStore`, and the read path would keep its wire form.
Adding graph operations to the protocol is additive to version 1.

## Evidence

Tests against a real `noetaxisd run` over real sockets, each on its own state directory under `CARGO_TARGET_TMPDIR`, in `crates/noetaxis-daemon/tests/`.
The PostgreSQL ones follow the fixture rule: they skip without `NOETAXIS_TEST_POSTGRES_URL` and fail when `CI` is set without it.

Registration of every kind (AC-1):

- `sources.rs`, `each_local_kind_registers_with_one_event_on_the_stream_and_in_replay`: a SQLite file, a DuckDB file, a directory of CSV files, a Parquet file and a JSON file from the committed fixtures each register with a `src_` ID, one `source.registered` event with the workspace's next sequence number and the source's name and kind as payload, delivered on the live stream and by replay, and the fixtures' bytes unchanged.
- `sources_postgres.rs`, `a_postgres_source_registers_by_env_reference_with_one_event_on_the_stream_and_in_replay`: the same for a PostgreSQL URL on the fixture.

Discovery, the read path and restarts (AC-7):

- `sources.rs`, `discovery_keeps_one_graph_per_source_records_once_per_key_and_survives_a_restart`: a CSV directory source records the tables `users`, `payments` and `events` and the relationships `payments.user_id->users.id` and `events.user_id->users.id` with one `source.discovered` event; a retried key answers the first response and records no revision; a SQLite source of the same workspace gets a graph file of its own and leaves the first unchanged; `graphs/` holds exactly one file per discovered source; a new key records revision 2; after a restart both graphs read back unchanged and a discovery records the next revision.
- `sources_postgres.rs`, `discovery_of_the_ledger_beside_a_csv_source_is_recorded_once_per_key_and_survives_a_restart`: the fixture's `ledger` schema with the declared `transfers.payer->accounts.id`, whose graph node carries the constraint `transfers_payer_fkey` when the file is opened with the core's `GraphStore::open_existing`, and the inferred `statements.account_id->accounts.id`, beside a CSV source; a retried key records no revision, before and after a restart; both graphs read back unchanged after the restart, and the ledger is discovered again as revision 2 with the password its reference names, without the client supplying it.

Removal, the sweep and refusals:

- `sources.rs`: `a_source_is_listed_shown_and_removed_with_its_event_and_its_graph_file`, `a_starting_daemon_deletes_the_graph_files_and_stored_secrets_of_sources_that_are_gone` and `a_discovery_that_cannot_open_its_source_records_nothing`.
- The unit test `service::sources::tests::graph_files_and_their_sidecars_name_their_source`.
- The store's part, in `tests/store.rs`: `a_discovery_records_one_event_and_leaves_the_source_as_it_is`, `every_source_transition_writes_exactly_one_event_with_the_next_sequence_number` and `a_keyed_source_write_sent_twice_commits_once_and_returns_the_same_response`; in `tests/store_migrations.rs`, `the_store_is_at_version_3_with_idempotency_keys_from_step_2_and_sources_from_step_3` and `a_version_2_store_with_data_is_migrated_to_version_3_with_its_data_intact`.
- Through the client, `crates/noetaxis-cli/tests/daemon_source.rs`, `discover_prints_its_counts_and_show_prints_the_recorded_graph`.

These run under `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon`, and the client's under `cargo test --workspace`, and both in the workspace `Test` step of the `rust` CI job.
That the CLI's graph tests are unchanged is checked by `git diff 01473a87b16403848faa530d65523ca6307c5927 HEAD -- crates/noetaxis-cli/tests/graph.rs crates/noetaxis-cli/tests/graph_import.rs crates/noetaxis-cli/tests/discover.rs` printing nothing, and they run in `cargo test --workspace`.

This decision adds no crate.
