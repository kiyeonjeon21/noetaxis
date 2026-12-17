# ADR 0013: Data Context Graph model and storage

Status: Accepted (2026-12-16), amended by [ADR 0022](0022-workspace-graph-location.md) for the graphs of the daemon's workspaces

Note (2026-12-18): [ADR 0022](0022-workspace-graph-location.md) decides where a workspace's graph lives.
The daemon keeps one graph file of this record per registered source, `<state-dir>/graphs/<SOURCE_ID>.sqlite3`, and the workspace store holds no graph rows.
`noetaxis discover --graph <FILE>` and the `graph` commands are unchanged and never read or write the daemon's `graphs` directory.
A backup or export of the daemon does not carry the graph files, so a restored source shows no graph until it is discovered again.

## Context

The first three milestones of Phase 3 compute what a source holds and print it: `profile`, `discover`, `model`, `resolve` and `metric` store nothing ([ADR 0010](0010-intelligence-engine-boundary.md), [ADR 0011](0011-semantic-layer-and-engine-evaluation.md), [ADR 0012](0012-profiling-dialect-layer-and-resource-budget.md)).
A user who rejects a join today writes it into a verdicts file and passes `--verdicts` on every run.
[master-prompt.md](../master-prompt.md) section 6.5 asks to evolve the `.datactx` concept into a persistent, versioned Data Context Graph with typed nodes and typed edges, stable identifiers, explicit schema versioning and traversal for relevant context, without an external graph database, and to evaluate in-memory graph structures with SQLite-backed persistence.
Section 6.6 asks to keep inferred, observed and approved knowledge distinguishable, to support revision and conflict detection, and not to let untrusted content silently modify trusted memory.
Section 22 asks for SQLite in WAL mode, explicit migrations and crash-safe state transitions.

[ADR 0005](0005-sqlite-wal-persistence.md) chose SQLite in WAL mode for the Phase 4 workspace store and lists context graph nodes, edges and knowledge revisions among its possible contents, but leaves its schema to Phase 4 and verifies none of its WAL properties.
The oracle's `.datactx/` folder belongs to the TypeScript implementation: its format and its runtime identifiers do not change while it is the oracle (AGENTS.md, "Product direction"), and importing it is a later milestone.

The fourth milestone records discovery into such a graph.
This record answers these questions; [ADR 0014](0014-knowledge-status-and-revision-semantics.md) answers what the statuses, decisions, revisions and conflicts mean.

1. Where the graph file lives, and how it relates to the ADR 0005 store.
2. Whether the graph is held in memory and persisted, or queried in SQLite.
3. Which node and edge types exist, and how a node is identified.
4. How the file's schema is versioned and migrated.
5. What one revision stores.
6. Which Cargo feature links the store, and where `rusqlite` types may appear.
7. Which source a graph holds.
8. What a traversal returns.
9. Which commands expose the graph.
10. What is verified about WAL mode.

## Alternatives

### Location

#### Inside `.datactx/`, beside the oracle's artifacts

A graph file there would sit next to the files it is meant to replace one day.
It would also write into a folder the oracle owns and the oracle's tools read, which this milestone must not touch.
Rejected.

#### A default location, such as a file beside the source or in a user directory

A default would save typing `--graph`.
A file beside a source writes next to data the user may not own, a source given as a PostgreSQL URL has no directory, and a user directory is a decision of the Phase 4 workspace, which this milestone must not fix.
Rejected.

#### An explicit path on every command

This is the chosen option.

### Relation to the ADR 0005 store

#### Tables inside the Phase 4 workspace database

The graph would be the first part of the workspace schema.
That would fix the workspace's schema, file location and migration mechanism before Phase 4 designs them.
Rejected.

#### A separate file with its own schema and version

This is the chosen option.

### Model and storage

#### An external graph database

Section 6.5 says the initial implementation should not require one, and it would add a server or a second embedded engine beside SQLite.
Rejected.

#### A graph queried in SQLite

Traversal and the conflict checks would be SQL over node and edge tables, such as recursive common table expressions.
All graph logic would then sit in the feature-gated store module, so `cargo test -p noetaxis-core --no-default-features` could not test it, and every rule would be written twice, once in SQL and once in the Rust that builds the rows.
Rejected for this milestone, whose graphs are one source each.

#### An in-memory model with SQLite persistence

The typed model, the snapshot of a run, the conflict checks, the semantic model read back and the traversal are plain Rust over plain data; SQLite stores rows and reads them back.
This is the chosen option.

### Revisions

#### A diff per revision

Each run would store only what changed since the previous one.
Reading a revision would replay every diff before it, and a bug in diffing would corrupt every later revision.
Rejected.

#### Rows updated in place, with no history

This is the smallest file, but an earlier run could no longer be read, and section 6.6 asks for revisions.
Rejected.

#### A full snapshot per revision

This is the chosen option.

### The Cargo feature

#### Reusing the `sqlite` connector feature

The store needs `rusqlite`, which the `sqlite` feature already pulls in.
But `sqlite` means "link the read-only SQLite connector": a build that wants the graph store would compile the connector, and a build that wants the connector would compile a read-write store beside it.
Rejected.

#### A new feature that pulls in the same `rusqlite`

This is the chosen option.

## Choice

### Location

The graph file is always named explicitly: `noetaxis discover <PATH>... --graph <FILE>` and `noetaxis graph show|accept <KEY>|reject <KEY> --graph <FILE>`.
There is no default location and no environment variable.

`GraphStore::create_or_open` (used by `discover --graph`) creates the file when it does not exist, and `GraphStore::open_existing` (used by the `graph` commands) refuses a missing file with `no graph file exists at this path` and creates nothing.
Neither creates a parent directory.

Before anything is opened or created, both refuse a path inside a `.datactx` folder: a path with a component named `.datactx`, compared without regard to ASCII case, as written, or once the path or its parent directory is resolved when it exists, so a symbolic link into a `.datactx` folder is refused too.
The error is `Error::GraphStore`, which reads `graph file <path>: a graph file is never created or opened inside a .datactx folder`, and the CLI prints it as one `error:` line with exit status 1.
A file named `graph.datactx` or a folder named `datactx` is not refused.

### Relation to ADR 0005

The graph store links SQLite through the one pinned `rusqlite` line, `rusqlite` 0.44 with `bundled`, `column_decltype` and `hooks` in the root `Cargo.toml` (`libsqlite3-sys` 0.41.0 in `Cargo.lock`), the same line as the SQLite connector, so the workspace still links one SQLite ([ADR 0004](0004-connector-strategy-adbc-deferred.md), ADR 0005).
No dependency and no crate was added.

The graph file is a file of its own, with its own tables and its own schema version.
It does not fix the schema, the location, the migration mechanism or the journal settings of the Phase 4 workspace store, and holds no workspace, session, block or event.
Phase 4 may keep it as a separate file the workspace refers to, import it, or replace it; ADR 0005's decision is unchanged.
[ADR 0022](0022-workspace-graph-location.md) decides it for Phase 4: the daemon keeps one graph file of this record per registered source in its state directory, and the store holds no graph rows.

### In-memory model with SQLite persistence

The module `noetaxis_core::graph` (`crates/noetaxis-core/src/graph.rs` and `src/graph/`) is engine-free and compiled in every build:

- `graph::model` - the node and edge kinds, `Status`, the identifiers, `Revision`, `Decision`, `ConflictReason`, `Conflict`, `RunSnapshot`, `IngestItem`, `GraphView` and `GRAPH_SCHEMA_VERSION`.
- `graph::record` - `observe`, which runs one recording run of discovery through the `Connection` trait and returns a `RunSnapshot`; `conflict_candidates`; and `GraphView::semantic_model`, which rebuilds the semantic model from the graph.
- `graph::traverse` - `traverse`, which returns the part of a graph relevant to some terms or tables.
- `graph::store` - `GraphStore`, the SQLite persistence, compiled only with the `graph-store` feature.

`GraphStore::view` reads the latest state into a `GraphView`, the nodes and edges in memory; the semantic model, the conflict checks and the traversal work on that value.
The store's SQL reads and writes rows; it computes no graph property.

### Nodes and edges

Every node has one of nine kinds, `NodeKind`: `source`, `table`, `column`, `relationship`, `entity`, `dimension`, `measure`, `glossary-term` and `observation`.
Every edge has one of twelve kinds, `EdgeKind`, directed from its `from` node to its `to` node:

| Edge | From | To |
| --- | --- | --- |
| `contains` | source | table |
| `has-column` | table | column |
| `from-column` | relationship | its referencing column |
| `to-column` | relationship | its referenced key column |
| `describes-table` | entity | table |
| `has-dimension` | entity | dimension |
| `has-measure` | entity | measure |
| `belongs-to`, `has-many`, `has-one` | entity | entity |
| `maps-to` | glossary term | table or column |
| `about` | observation | table or column |

Nodes and edges carry a `Status` (ADR 0014), an optional confidence and their facts as a JSON object of properties; a node also carries its `Decision` when it is read from a decided relationship.
What a recording run writes for each kind, in which order and with which properties, is the module documentation of `graph::record`.
A run writes no `maps-to` edge; the kind exists for items supplied with `GraphStore::ingest`.

### Identifiers

A `NodeId` is the kind's name, a colon and the `Display` of the `ident` types it is built on, every part double-quoted with any embedded double quote doubled:

| Kind | Identifier |
| --- | --- |
| source | `source:"<source>"` |
| table | `table:"<source>"."<schema>"."<table>"` |
| column | `column:"<source>"."<schema>"."<table>"."<column>"` |
| relationship | `relationship:<from column>-><to column>`, each column as above without its prefix |
| entity | `entity:"<source>"."<entity>"` |
| dimension, measure | `dimension:"<source>"."<entity>"."<name>"`, `measure:...` likewise |
| glossary term | `glossary-term:"<source>"."<term>"` |
| observation | `observation:<table>/<kind>` or `observation:<table>."<column>"/<kind>`, the table as above without its prefix |

An identifier is source-qualified, keeps every name verbatim, case included, and is the same on every run over the same source.
A relationship's `relationshipKey`, `from_table.from_column->to_table.to_column` with bare table names, is its `key` property, not its identifier, so two relationships between same-named tables of different schemas have two identifiers and one key.
An `EdgeId` is `<kind>(<from>, <to>)`, so a pair of nodes has at most one edge of each kind.

### Schema version and migrations

`GRAPH_SCHEMA_VERSION`, a public constant, is 2, and the file holds it as `PRAGMA user_version`.
`graph::store::MIGRATIONS` is the numbered ladder, each step with the version it brings the file to:

1. `meta` (the bound source), `revisions`, `nodes`, `edges` and the append-only `decisions` table with its two triggers.
2. `conflicts` and `items`.

Every table is `STRICT`.
Opening a file reads `user_version` first, before the journal mode is set and before anything is written:

- a version above `GRAPH_SCHEMA_VERSION` is refused with `Error::GraphSchemaVersion`, which reads `graph file <path> has schema version <found>, but this build supports at most version <supported>`, and the file is left as it was;
- version 0 with any table in `sqlite_schema` is refused as `the file is a database without a graph schema version, not a graph file`, and a file that is not a SQLite database is refused by SQLite;
- version 0 with no table, a new file, and any version below the current one are migrated by every step above the file's version, in order, in one transaction that also sets `user_version`.

A new step is appended with the next number; a step is never edited once released, since a file at its version would not run it again.

### One revision

Each recording run appends one row to `revisions` (its number and observation time) and one row per node and per edge to `nodes` and `edges`, keyed by `(revision, id)`: the full snapshot of what the run found.
Decisions, conflicts and the items outside the revisions have their own tables (ADR 0014).

The cost is size: every run stores every node and every edge again, the profile facts of every table and column included, with their top values, whether or not anything changed.
A graph file grows linearly with the number of recording runs, and nothing compacts or prunes old revisions.

### The `graph-store` feature

`graph-store = ["dep:rusqlite"]` is a fourth feature of `noetaxis-core`, off by default like the three connector features.
It compiles `graph::store` only; the rest of `graph` compiles without it.
The CLI enables it beside `sqlite`, `duckdb` and `postgres`.
With only `graph-store`, the SQLite connector is not compiled; with only `sqlite`, the store is not.

The AGENTS.md rule "no `rusqlite` type appears outside the `sqlite` module" is amended: in the library, a `rusqlite` type appears only in the `sqlite` module and in `graph::store`.
The store opens its own read-write connection, with `SQLITE_OPEN_READ_WRITE`, `SQLITE_OPEN_NO_MUTEX` and, for `create_or_open`, `SQLITE_OPEN_CREATE`, to its own file.
It shares no connection, no code and no setting with the SQLite connector, and never reuses or loosens the connector's read-only layers: the connector still opens every source read-only and refuses every statement that is not a single read-only statement.
The `graph` module holds one `cfg(feature` attribute, the one that compiles `store`; the intelligence modules hold none, and the only change in them is the public, engine-agnostic `intelligence::measure_value_overlap`.

### Source binding

A graph file holds one source.
The first recording run stores its `SourceId` in `meta`, and a later run over another `SourceId` is refused with `Error::GraphInput`, naming both sources, before any statement runs.
The `SourceId` is the one the connector gives the session: in the CLI, the path as typed (the first file of a session over several data files) or the PostgreSQL URL without its credentials.
The same files typed under another path, such as an absolute path after a relative one, are therefore another source and are refused.

### Traversal

`traverse(view, selector)` returns a `Subgraph` for a `Selector`:

- `Selector::Tables` names tables by their bare name; every table node of that name is selected.
- `Selector::Terms` resolves each term with `resolve_terms` (at most five matches each) over the term catalog of the semantic model rebuilt from the graph, with the graph's glossary term nodes merged at `GLOSSARY_CONFIDENCE_FLOOR`; the table of every match is selected.

The `Subgraph` holds five lists, each sorted in a total order, so the same graph and the same selector give the same value:

| Field | Item fields, in order | Contents | Order |
| --- | --- | --- | --- |
| `tables` | `schema`, `name`, `status` | the selected tables and the table at the other end of every relationship below | schema, then name |
| `columns` | `schema`, `table`, `name`, `status`, `declared_type` | the columns of the selected tables | schema, table, name |
| `relationships` | `key`, `from`, `to`, `status`, `decision`, `confidence`, `cardinality`, `stale` | every relationship with an endpoint in a selected table, decided ones included, as `GraphView` shows them | key, then node identifier |
| `entities` | `name`, `table`, `belongs_to`, `has_many`, `has_one` | the entities whose table is in `tables` | name, then table |
| `measures` | `name`, `agg`, `column`, `grain` | the measures of those entities | grain, then name |

`from` and `to` are `table.column` with the bare table name, `confidence` is from 0 to 100 (for a decided relationship, the one it had when decided), and `stale` is ADR 0014's marker.
The module documentation of `graph::traverse` is the specification; no CLI command calls it in this milestone.

### Commands

- `noetaxis discover <PATH>... --graph <FILE>` opens or creates the graph file before any source is opened, prints the `discover` document as without `--graph`, apart from `observedAt`, records the run as one revision with the same tables, limits, row budget and observation time, and writes one `conflict: <key>: <reason>` line on stderr per conflict the run recorded.
  Its exit statuses are those of `discover`: a conflict leaves status 0, and an error of the graph file is status 1 with one `error:` line.
- `noetaxis graph show --graph <FILE>` prints one JSON document, `{"schemaVersion","source","revision","observedAt","relationships":[{"key","from":{"table","column"},"to":{"table","column"},"status","decision","decidedBy","decidedAt","confidence","cardinality","kind","stale","conflicts":[{"reason","revision"}]}],"entities":[{"name","table","status","confidence","belongsTo","hasMany","hasOne"}]}`, relationships ordered by confidence descending, then key ascending, entities in model order; the same graph state prints the same bytes.
- `noetaxis graph accept <KEY> --graph <FILE>` and `noetaxis graph reject <KEY> --graph <FILE>` record a decision by `relationshipKey` and print `{"key","status","decision"}` on one line.

The three `graph` commands open no source and exit 0 on success, 1 on an error with one `error:` line and nothing on stdout, and 2 on a usage error; `crates/noetaxis-cli/src/graph.rs` and each command's long help are the specification of the output.
Without `--graph`, `discover` runs the code it ran before and creates no file.

### WAL mode and atomic writes

Opening a file sets `PRAGMA journal_mode = wal`, checks that SQLite reports `wal`, and turns `foreign_keys` on.
Every logical write, one recording run, one decision, one ingest or one glossary, is one transaction begun with `BEGIN IMMEDIATE`, and a migration is one transaction.
The store does not set `synchronous`, `busy_timeout` or any checkpoint setting, so they are the bundled SQLite's defaults.

What a named test of this milestone shows:

- The file is in WAL mode: `tests/graph_store.rs` `graph_file_is_in_wal_mode` reads `journal_mode` `wal` on a written file and the header bytes 18 and 19 as 2 and 2, and the CLI test `recorded_decisions_survive_a_second_recording_run_on_the_hard_dataset` reads the same two bytes after `discover --graph`.
- A write that fails or is abandoned before commit leaves the last committed state: `tests/graph_store.rs` `interrupted_write_leaves_the_last_committed_state` fails a recording run inside its transaction after its revision and first nodes are written, fails a decision and a run over another source, then drops an uncommitted transaction that wrote a revision, a node and a decision, reopens the file and compares the latest revision, the revisions, the decisions, the conflicts and the view with the state read before.
  That a dropped `rusqlite` 0.44 `Transaction` rolls back is also its default `DropBehavior::Rollback` in `rusqlite-0.44.0/src/transaction.rs`.
- A file of a newer version is refused and left unchanged: `tests/graph_store.rs` `refuses_a_newer_version_and_leaves_the_file_unchanged` compares the bytes of a WAL file and of a rollback-journal file, and the directory listing, before and after both open calls, and checks that the rollback-journal file was not switched to WAL; the CLI test `a_graph_file_of_a_newer_schema_version_is_refused_unchanged` does the same for `graph show`.

Not verified:

- That a committed write survives a process crash, an operating system crash or a power loss, under the default `synchronous` setting or any other.
- How readers and writers in several processes interact, such as `graph show` during a recording run, or two recording runs at once.
- How the WAL file grows and is checkpointed over long use, and how WAL mode behaves on a network file system.

## Trade-offs

An explicit path costs typing and gives no place where a user's graphs are found; it keeps this milestone from deciding the Phase 4 workspace layout.

An in-memory model makes every graph rule testable without an engine, at the cost of reading the whole latest revision for any question, which suits a graph of one source and would not suit a large or federated one.

A full snapshot per revision makes every revision readable on its own with one query, at the cost of a file that grows with every run even when nothing changed.

A separate feature keeps the connector and the store independent, at the cost of a fourth feature to lint and test on its own; `rusqlite` is still compiled with the `hooks` and `column_decltype` features the store does not use, because the workspace pins it once.

With `--graph`, the CLI profiles and discovers twice in one session, once for the printed document and once inside `GraphStore::record_discovery`, so the statements a run sends double.
The recording also keeps its write transaction open while those statements run, so the file has a pending write for that whole time; how another process that writes the same file meanwhile behaves is not verified.

`graph show` opens the file for writing: it sets WAL mode and migrates a file of an older version, so it is not a read-only inspection of the file's bytes.

## Limitations

- A graph holds one source; a graph spanning federated sources is Phase 8.
- A recording run that fails after the graph file was created, such as one whose source cannot be opened, leaves a graph file at the current schema version with no source and no revision: `noetaxis discover no/such.csv --graph <file>` exits 1 and `graph show` on that file then prints `"source":null,"revision":null`.
- Revisions are never pruned or compacted, and there is no command to read an earlier revision; the library reads one with `GraphStore::nodes_at`, `edges_at` and `relationships_at`.
- The source binding compares `SourceId`s as text, so the same files under another path are refused as another source, and a renamed file is a new source.
- Importing a `.datactx` folder and a portable export and import of the graph are later milestones, and the traversal has no CLI command, MCP tool or agent use yet.
- No glossary or ingest command exists in the CLI; `GraphStore::record_glossary` and `GraphStore::ingest` are library calls only.
- The WAL properties listed above as not verified remain open, as they are in ADR 0005.

## Reversibility

The graph file is new and nothing outside this repository reads it, so its tables can change through a new migration step; a step already released is never edited.
Moving the graph into the Phase 4 workspace database later is an import of the graph's rows; the model, the snapshot and the traversal do not depend on where the rows live.
Choosing a default location later adds one; it changes no file.
Replacing full snapshots by diffs would be a migration that rewrites the `nodes` and `edges` tables and a change of `GraphStore`'s readers only.
The feature can be merged into another or renamed with the CLI manifest; no published crate depends on it.

## Evidence

- [master-prompt.md](../master-prompt.md) sections 6.5 (the Data Context Graph, typed nodes and edges, stable identifiers, schema versioning, traversal, in-memory graph structures with SQLite-backed persistence), 6.6 (revision, conflict detection, inferred, observed and approved knowledge kept distinguishable) and 22 (SQLite in WAL mode, explicit migrations, crash-safe state transitions).
- Code: `crates/noetaxis-core/src/graph.rs` (the module documentation), `src/graph/model.rs` (`NodeKind`, `EdgeKind`, `Status`, `NodeId`, `EdgeId`, `GRAPH_SCHEMA_VERSION`), `src/graph/store.rs` (`MIGRATIONS`, `GraphStore`, `refuse_datactx`), `src/graph/record.rs` (`observe` and the snapshot), `src/graph/traverse.rs` (`Subgraph`), `src/error.rs` (`Error::GraphStore`, `Error::GraphSchemaVersion`, `Error::GraphInput`), `crates/noetaxis-core/Cargo.toml` (`graph-store`) and `crates/noetaxis-cli/src/main.rs` and `src/graph.rs`.
- Tests that assert the claims of this record:
  - `crates/noetaxis-core/tests/graph_store.rs`, which needs only `graph-store`: `graph_file_is_in_wal_mode`, `interrupted_write_leaves_the_last_committed_state`, `migrates_an_older_version_and_keeps_content` (a version 1 file the test builds with step 1 alone, migrated with its source, revision, relationship and decision intact, then written at version 2), `refuses_a_newer_version_and_leaves_the_file_unchanged`, `refuses_a_path_inside_datactx_and_creates_nothing` (an existing and a missing `.datactx` folder, a symbolic link to one, and a missing parent directory), `a_database_that_is_not_a_graph_file_is_refused_unchanged`, `same_source_twice_yields_the_same_identifiers` (identical node and edge identifiers on two runs, and a run over another source refused naming both) and `each_run_appends_one_revision_and_earlier_revisions_stay_readable`.
  - The unit tests `graph::model::tests::identifiers_are_source_qualified_and_case_preserving`, `graph::store::tests::migrations_are_numbered_in_order_up_to_the_schema_version` and `a_path_inside_datactx_is_refused`, and `graph::traverse::tests`.
  - `crates/noetaxis-core/tests/graph_discovery.rs`, which needs `duckdb` and `graph-store`: `traversal_returns_the_documented_structure` asserts every field of the subgraph of the table `acct` and of the term `billings` on `evals/dataset-hard` with its glossary.
  - `crates/noetaxis-core/tests/graph_sqlite.rs`, which needs `sqlite` and `graph-store`: `the_sqlite_fixture_is_recorded_with_every_status` records `fixtures/sample.db` opened read-only through the connector and checks its bytes unchanged and no `-wal` or `-journal` file beside it.
  - `crates/noetaxis-cli/tests/graph.rs`: the end-to-end flow on `evals/dataset-hard`, the `.datactx` refusal with status 1 and nothing created, a newer schema version refused unchanged, missing graph files, usage errors and the help of every command.
- `rusqlite-0.44.0/src/transaction.rs` in `~/.cargo/registry` sets `drop_behavior: DropBehavior::Rollback` for a new `Transaction` and rolls back on drop.
- `git diff e76aafb..HEAD -- Cargo.lock` adds no package; it adds `serde` and `serde_json` to the dependencies of `noetaxis-cli`, both already pinned in the workspace.

The test commands that run these tests are `cargo test -p noetaxis-core --no-default-features --features graph-store` and `cargo test --workspace`; their results belong to the verification of this milestone, not to this record.
