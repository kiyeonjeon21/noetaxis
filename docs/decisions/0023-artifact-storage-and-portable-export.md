# ADR 0023: Artifact storage and portable export

Status: Accepted (2026-12-17)

## Context

The query milestone lets a session run an SQL block on a registered source through `noetaxisd` and keep the result.
A result can be far larger than any protocol message, it has to outlive the request that produced it and the daemon process, and a client reads it later, also after a restart.
The workspace store of [ADR 0017](0017-workspace-store-and-state-directory.md) holds metadata, one SQLite database in WAL mode, and its write rate is one commit per action; putting result rows in it would make every backup and every checkpoint carry them.
[ADR 0005](0005-sqlite-wal-persistence.md) already named `artifacts` as artifact references whose files live outside the database, and ADR 0017 left the portable export with artifact files to a later milestone.

The data plane is Arrow ([ADR 0003](0003-arrow-data-plane-and-version-pin.md)): the execution host yields `RecordBatch`es on the workspace's Arrow major 60, and Arrow IPC is Arrow's own serialization of those batches.
[master-prompt.md](../master-prompt.md), section 21, asks that no credential reach an analytical artifact, and ADR 0017's backup holds the store only.

This record decides how a result is kept, how it is read back, what bounds it, how it is removed, how the artifact directory recovers from a crash, and how a state directory is exported and restored.
The execution states, startup recovery of queries and the graceful shutdown are in [ADR 0024](0024-execution-states-recovery-and-shutdown.md).
The module documentation of `crates/noetaxis-daemon/src/artifact.rs`, `src/store/queries.rs`, `src/service/queries.rs`, `src/service/artifacts.rs` and `src/export.rs` is the specification; the wire form is "Queries and artifacts" of [docs/protocol/v1.md](../protocol/v1.md).

## Alternatives

### Where a result lives

- **Rows in the store.**
  Every backup, WAL and checkpoint would carry result rows, and a large result would hold the single writer for as long as it is inserted.
  Rejected.
- **Parquet files.**
  Parquet would add the `parquet` crate and its compression codecs for files the daemon itself writes once and reads back by row ranges, and its row groups are not the batches the engines produce.
  Rejected for this milestone; it is a non-goal.
- **Arrow IPC files outside the store, one per completed query, with a record in the store.**
  The engines' batches are written as they are, and the store keeps only metadata.
  This is the chosen option.

### The Arrow IPC format of the file

- **The IPC stream format.**
  A stream has no index: reaching row N means reading every message before it, or keeping offsets of our own.
  It allows a dictionary to be replaced between batches.
  Rejected for the kept file.
- **The IPC file format.**
  Its footer holds the schema and the location of every dictionary and record batch, so a reader seeks to a batch without reading the ones before it (`FileReader::set_index`), and a file without its footer does not open as an Arrow IPC file at all.
  It allows one dictionary per field: `FileWriter` refuses a dictionary that changes between batches.
  This is the chosen option for the kept file; pages are served in the stream format (below).

### What a page is

- **Byte ranges of the file.**
  A client would need the footer and would have to cut at message boundaries.
  Rejected.
- **A self-contained IPC stream per page, schema first.**
  Any Arrow IPC stream reader decodes a page without the others, and a page boundary does not have to fall on a batch boundary.
  This is the chosen option.

### When a result is bounded

- **Only the block's own row limit.**
  A block without a limit could fill the disk.
  Rejected.
- **A per-artifact row cap and byte cap that keep a truncated prefix, and a per-workspace quota that refuses.**
  A cap keeps what fits and says so with `truncated`; the quota refuses a result the workspace has no room for, since keeping a prefix of it would hide that the workspace is full.
  This is the chosen option.

### Export

- **The store backup alone, as ADR 0017 has it.**
  Restored artifacts would point at files that are not there.
  Rejected.
- **A copy of the whole state directory.**
  It would carry the file secret backend's `secrets/`, the local token and graph files that are live SQLite WAL databases.
  Rejected.
- **A consistent copy of the store, then the files of exactly the artifacts that copy records.**
  This is the chosen option.

## Choice

### Layout

Artifacts live in `artifacts/` (`ARTIFACTS_DIR`) of the state directory, created with mode 0700; each file is created with mode 0600.
A query has at most one artifact, kept as `artifacts/<QUERY_ID>.arrow`.
The file is named after the query, so its name is known before the recording transaction mints the artifact's `art_` ID, and the store keeps the path relative to the state directory, so a state directory can move.

| Path in the state directory | What it is | Mode |
| --- | --- | --- |
| `artifacts/` | The artifact directory | 0700 |
| `artifacts/<QUERY_ID>.arrow.tmp` | A result being written; never recorded | 0600 |
| `artifacts/<QUERY_ID>.arrow` | A finished artifact file, recorded once its transaction commits | 0600 |

### The write sequence

The query's driver writes the result on blocking threads through `ArtifactWriter`, in this order:

1. create `<QUERY_ID>.arrow.tmp` with mode 0600 and write the IPC file header and schema (`FileWriter::try_new_with_options`);
2. write each record batch as it arrives, keeping the row count of every batch written; a batch without rows is not written;
3. write the footer (`FileWriter::finish`, which flushes but does not sync);
4. sync the file (`File::sync_all`);
5. rename it to `<QUERY_ID>.arrow`;
6. sync the artifact directory, so the rename is durable; if that sync fails, the file is removed and the query fails;
7. record the artifact in the store, in the transaction that completes the query (ADR 0024).

So a recorded artifact always names a complete file whose bytes and name were synced before the record committed.
`ArtifactWriter::abort`, and dropping an unfinished writer, remove the temporary file.
A failure of the file itself ends the query `failed` with `internal`, and the file is removed.

What is synced, by platform:

- On macOS, `File::sync_all` is `fcntl(F_FULLFSYNC)`, for the file and for the directory alike; on Linux it is `fsync` (the `std` source of the local rustc 1.94.1 toolchain, `library/std/src/sys/fs/unix.rs`, `File::fsync`, read in its rendered form under `share/doc/rust/html/src/std/sys/fs/unix.rs.html`).
- The record that follows is a SQLite commit with `synchronous=FULL`, which on macOS syncs with `fsync`, not `F_FULLFSYNC` (ADR 0017, "Synchronous").

That an artifact or its record survives a host power loss is not verified, on either platform.
What is verified is a process killed at any point: a record never names a missing or partial file, and the next start removes every file no record names (below).

### Metadata

The `artifacts` table of migration step 4 keeps, per artifact, and the protocol's `Artifact` shows:

| Field | Meaning |
| --- | --- |
| `id` | Its `art_` ID |
| `workspace_id` | The workspace it belongs to |
| `query_id` | The query that produced it, unique: one artifact per query |
| `block_id` | The `sql` block of that query on the wire; the store keeps the `table` block that shows it and the service maps it |
| `content_type` | `application/vnd.apache.arrow.file` (`FILE_CONTENT_TYPE`) |
| `created_at` | When it was recorded |
| `source` | Provenance: the source's ID, its name and kind when the result was read, and the engine the query ran on; never a location or a credential |
| `schema` | The Arrow schema, one column per field with its name, data type as Arrow writes it and nullability |
| `row_count`, `byte_size` | Rows kept and bytes of the finished file, footer included |
| `truncated` | Whether a cap left rows out |
| `execution` | Start, finish and duration, the block's `max_rows` and `statement_timeout_ms`, and the `row_cap` and `byte_cap` in force |
| `retention` | `keep_until_deleted` |

The store also keeps `relative_path` and `batch_rows`, the row count of each record batch in file order, neither of which is on the wire.
A trigger refuses any update of an artifact row: an artifact is never changed, only deleted.
Step 4 replaces the `queries` and `artifacts` tables of step 1, which no release ever wrote a row to, rather than altering them; released steps are unedited.

### Pages

`GET /v1/artifacts/{artifact_id}/page?offset=N&limit=M` reads rows `offset` up to `offset + min(limit, MAX_PAGE_ROWS)` (`MAX_PAGE_ROWS` is 100,000; the default limit is 8192).
`read_page` opens the file, reads its footer and dictionaries (`FileReaderBuilder::build`), checks that the footer lists as many batches as `batch_rows`, finds the first batch that overlaps the range from `batch_rows` alone, seeks to it with `FileReader::set_index`, reads only the overlapping batches, checks each one's row count against the record, and slices the first and the last.
It writes them with a `StreamWriter`, which writes the schema message first and the end-of-stream marker at `finish`, so every page is a whole IPC stream whose first message is the schema; the answer's content type is `application/vnd.apache.arrow.stream`.
A range at or past the end is a stream with the schema alone.
A file that does not match its record is refused and answered `internal`; a file a delete removed between the read of the record and the read of the file answers `unknown_artifact`.

### Retention

Every artifact's retention is `keep_until_deleted` (`RETENTION`): it is kept until a delete request, across restarts, and nothing removes it on a schedule.
A retention sweep by age or size is a non-goal of this milestone; the field exists so that a later policy is a new value, not a new field.

### Per-artifact caps and `truncated`

`ArtifactWriter` enforces two caps, `Caps`:

- **The row cap**: a batch that would pass it is cut to the rows that fit.
- **The byte cap**: the finished file, footer included, is never larger.
  Before a batch is written, its encoded size is measured with a fresh `StreamEncoder`, which also emits the batch's dictionaries, so the measure is at least what the file writer adds; with the bytes written so far and a bound on the footer, a batch that would pass the cap is cut to its longest prefix that fits, found by bisection.
  A byte cap below the size of a file without rows of the result's schema is refused before any file is left, and the query fails with `internal`.

Either cut sets `truncated` and stops the writer: the driver stops reading, cancels the execution and completes the query with what was kept.
A result whose rows end exactly at the row cap is not truncated.
A capped query is `completed` with `truncated` true, never `failed`: the caps bound what the daemon keeps, not what the query may return; the block's own `max_rows` is the query's limit, and passing it fails the query with `row_limit` (ADR 0024).

| Setting | Flag of `noetaxisd run` | Environment variable | Default |
| --- | --- | --- | --- |
| Row cap | `--artifact-max-rows <N>` | `NOETAXIS_ARTIFACT_MAX_ROWS` | 10,000,000 rows (`DEFAULT_MAX_ROWS`) |
| Byte cap | `--artifact-max-bytes <BYTES>` | `NOETAXIS_ARTIFACT_MAX_BYTES` | 1 GiB, 1,073,741,824 bytes (`DEFAULT_MAX_BYTES`) |
| Workspace quota | `--workspace-quota-bytes <BYTES>` | `NOETAXIS_WORKSPACE_QUOTA_BYTES` | 10 GiB, 10,737,418,240 bytes (`DEFAULT_WORKSPACE_QUOTA_BYTES`) |

Each is a positive integer; the flag wins over the variable, and an invalid value stops `run` before it starts, as for the other settings of `run`.

### The workspace quota

The quota bounds the bytes of all artifacts of one workspace together.
`Store::complete_query` checks it inside the transaction that records the artifact: the sum of the recorded `byte_size` of the workspace plus the new file must not pass it.
Two completions therefore cannot both pass a check that only one of them fits.
A refusal changes nothing in the store; the driver removes the file and ends the query `failed` with `quota_exceeded`, whose message names the needed bytes, the workspace, the quota and the bytes used.
No artifact record, no `table` block and no file is left.
Deleting an artifact frees its bytes.

### Deletion

`POST /v1/artifacts/{artifact_id}/delete` commits first, as one keyed write: the artifact's row is deleted, the `table` block that shows it gets `artifact_available` false with its version advanced, and one `artifact.deleted` event is recorded.
Only after the commit is the file unlinked and the directory synced.
So a record never points at a missing file: a crash between the commit and the unlink leaves a file no record names, which the next start removes.
From then on, the metadata, a page and a second delete answer `unknown_artifact`; the query keeps its `artifact_id`, and the `table` block keeps its schema and row count.
The artifact's ID stays in the `minted_ids` ledger, so it is never reused.

### Orphan cleanup at startup

`noetaxisd run`, after it recorded unfinished queries as interrupted (ADR 0024) and before its readiness line, sweeps the artifact directory (`ArtifactDir::sweep`): it removes every entry that is not the file of a recorded artifact, temporary files and finished files whose record never committed alike.
It also checks each recorded file: a recorded file that is missing, or whose footer does not read, stops the start with one `error:` line naming the artifact, rather than serving a record without its data.

### Export

`noetaxisd export <DEST>` writes a portable export of the state directory, also while a daemon runs and commits on it; like `backup`, it takes no daemon lock.
`DEST` must not exist or must be an empty directory; it is created, or narrowed, to mode 0700.
The export holds exactly:

```text
DEST/store.sqlite3                 the store, copied with VACUUM INTO (Store::backup)
DEST/artifacts/<QUERY_ID>.arrow    the file of every artifact that copy records
```

Each file is 0600 and synced, and each directory synced.
The order is the store first, then the files: the export reads its own copy of the store read-only (`Store::recorded_artifacts`) and copies each recorded file from the live artifact directory.
An artifact file never changes once recorded, and a deletion removes the record before the file, so the only way a recorded file can be missing is that the running daemon deleted its artifact after the store was copied.
The export then discards everything it wrote and starts again from a new copy of the store, at most `EXPORT_ATTEMPTS` (5) times in all, and then fails with "the running daemon deleted an artifact while its file was copied, in each of 5 attempts; nothing was exported".
A failed export leaves no partial export: it removes what it wrote, and `DEST` too when it created it.
The export holds every write committed before its last store copy began, with the same IDs and sequence numbers.

What is not exported, and why:

- **The secret backend's items (`secrets/`) and the Keychain**: an export is meant to be carried, and a password must never be in one ([ADR 0021](0021-credentials-and-secret-storage.md)).
  The store holds references only, so the export holds no credential.
- **The local token and the listen address**: they belong to one run of one daemon, and a token in an export would let whoever holds it talk to that daemon.
- **The lock file and the store's `-wal` and `-shm` files**: the `VACUUM INTO` copy is a whole database without them.
- **Graph files (`graphs/`)**: they are live SQLite WAL databases of the core's graph store, which a byte copy beside a running daemon can tear or leave without its latest commits (ADR 0017, "Backup"), and they are derived from the sources, which a restored daemon can discover again.

### Restore

`noetaxisd --state-dir <NEW> restore <EXPORT>` fills a new state directory, which must not exist or must be empty:

1. it creates or narrows the directory to 0700 and takes its lock, so no daemon starts on it meanwhile;
2. it checks that the export's store opens as a store, and that every artifact it records has a file of the recorded size whose Arrow IPC footer reads;
3. it copies the store and those files with owner-only modes and syncs them;
4. it opens the restored store with `Store::open` and prints `ok <NEW>`.

A failed restore leaves the state directory as it found it.
Then `noetaxisd --state-dir <NEW> run` serves the workspaces, sessions, events, queries and artifacts of the export with the same IDs and sequence numbers, and records every query the export holds `queued` or `running` as `interrupted` (ADR 0024).
A source with a `stored` credential reference connects again only where the same backend holds its item (ADR 0021, "Backups and restoring"); with the file backend that is never the case, since `secrets/` is not exported.

## Trade-offs

Files outside the store keep backups and checkpoints small and the writer free, at the cost of two things that must agree, the record and the file, which the write order, the delete order and the startup sweep keep in agreement.
The file format costs a footer that must be written last, so a partly written file is not readable; that is wanted, since a partial file must never be served.
Its one dictionary per field means a result whose dictionary changes between batches cannot be kept; the DuckDB `ENUM` column of the tests keeps one dictionary across its batches, and whether every engine and type does is not verified.
Serving pages as streams decodes and re-encodes the overlapping batches for every page, in exchange for pages any stream reader takes and boundaries that ignore batches.
The quota check reads the sum of the workspace's artifact sizes in the completing transaction, one aggregate per completion.
Retrying an export from scratch when a file vanished costs a second store copy, in exchange for an export that is always one consistent point.

## Limitations

- Host power loss: that an artifact file or its record survives it is not verified; the store commit is not `F_FULLFSYNC` on macOS.
- No retention sweep: an artifact stays until it is deleted, and the quota is what bounds a workspace.
- A result whose dictionary changes between batches fails with `internal`, as the file format allows one dictionary per field.
- Artifacts are uncompressed: `arrow-ipc` is built without its `lz4` and `zstd` features.
- An export does not carry graph files, so a restored source shows no graph until it is discovered again, while its earlier `source.discovered` events stay in the log.
- An export does not carry stored secrets, so a restored PostgreSQL source with a `stored` reference needs its password registered again unless the same Keychain still holds it.
- An export retries at most five times when the running daemon keeps deleting artifacts, then fails.
- The artifact directory, like the store, is meant for a local filesystem; a network filesystem is not verified.

## Reversibility

The format is recorded per artifact in `content_type`, so a second format, such as Parquet, is a new content type that readers dispatch on, with no migration of existing files.
The caps and the quota are settings of `run`; changing a default changes `artifact.rs` only and affects results kept afterwards.
`retention` is a text column, so a sweep by age is a new value and a startup or periodic task, with no migration.
Adding graph files to the export would need a consistent copy of each graph database, such as `VACUUM INTO` through the core's graph store, and a new entry in the export layout; existing exports stay restorable.

## Evidence

Tests of this decision run under `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon`, each daemon test against a real `noetaxisd run` on its own state directory under `CARGO_TARGET_TMPDIR`, unless noted.
The PostgreSQL tests are in `crates/noetaxis-daemon/tests/queries_postgres.rs` and follow the fixture rule: they skip without `NOETAXIS_TEST_POSTGRES_URL` and fail when `CI` is set without it.
A test named with `::` is a unit test in its source file.

Artifacts of completed queries and their metadata (AC-1):

- `a_duckdb_query_over_csv_and_an_sqlite_query_complete_with_an_artifact_and_a_table_block` (`tests/queries.rs`): the `art_` ID, content type, creation time, query and block IDs, source provenance, workspace, schema names and types, row count equal to the result's, byte size equal to the file's, execution metadata and `keep_until_deleted`.
- `a_native_postgres_query_completes_with_an_artifact_and_its_metadata` (`tests/queries_postgres.rs`).
- The store's records: `a_completion_records_its_three_events_atomically_with_consecutive_numbers` (`tests/store.rs`), and `the_queries_and_artifacts_tables_hold_what_their_records_need` and `a_version_3_store_with_data_is_migrated_to_version_4_with_its_data_intact` (`tests/store_migrations.rs`).

The file format, the write sequence and the readers, in process (`tests/artifact_files.rs`):

- `a_multi_batch_table_round_trips_with_its_batch_rows`, `field_and_schema_metadata_survive_the_round_trip` and `dictionary_and_nested_columns_from_duckdb_over_fixture_data_survive_the_round_trip`.
- `an_aborted_or_dropped_writer_leaves_no_file`.
- `pages_smaller_than_a_batch_and_across_batch_boundaries_equal_the_whole`, `a_page_is_at_most_the_maximum_page_size`, `a_page_past_the_end_is_a_schema_only_stream` and `a_page_of_a_file_that_does_not_match_its_record_is_refused`.

Pages over HTTP (AC-3):

- `a_large_result_read_by_pages_smaller_than_the_artifact_equals_the_direct_result` (`tests/artifacts.rs`): a result of several batches of 8192 rows, read by pages smaller than the artifact with boundaries inside batches, decoded with the `arrow-ipc` stream reader, each page starting with the schema, concatenated equal to the same query read straight from the core.
- `a_page_at_or_past_the_end_is_a_schema_only_stream` (`tests/artifacts.rs`).
- `transport::http::tests::a_page_range_takes_whole_numbers_and_defaults` and the protocol crate's `local::tests::arrow_content_types_name_the_ipc_formats`.

Caps, quota and deletion (AC-6):

- In process: `a_low_row_cap_truncates_within_the_cap`, `a_low_byte_cap_truncates_within_the_cap`, `a_byte_cap_below_an_empty_result_is_refused_and_leaves_no_file`, `a_result_under_both_caps_is_not_truncated` and `remove_deletes_a_recorded_file_and_paths_outside_the_directory_are_refused` (`tests/artifact_files.rs`).
- `a_low_row_cap_and_a_low_byte_cap_truncate_within_the_cap_and_a_small_result_is_whole` (`tests/artifacts.rs`), with the row cap set by `--artifact-max-rows` and the byte cap by `NOETAXIS_ARTIFACT_MAX_BYTES`.
- `a_low_quota_fails_with_quota_exceeded_and_keeps_nothing_until_an_artifact_is_deleted` (`tests/artifacts.rs`), with the quota set by `--workspace-quota-bytes`, and the store's `the_artifact_quota_refuses_a_completion_and_a_deletion_frees_it` (`tests/store.rs`).
- `a_delete_removes_the_file_and_makes_the_metadata_and_the_pages_unknown` (`tests/artifacts.rs`), and `store::records::tests::a_table_configuration_without_availability_reads_as_available`.
- Through the client, `an_sql_block_runs_and_its_artifact_is_shown_paged_and_deleted` in `crates/noetaxis-cli/tests/daemon_query.rs`, run in `cargo test --workspace`.

Orphan cleanup and crashes (AC-7):

- `sweep_removes_temporary_and_unrecorded_files_and_keeps_recorded_ones` (`tests/artifact_files.rs`).
- `files_planted_in_the_artifact_directory_before_a_start_are_removed`, `a_recorded_artifact_whose_file_is_unreadable_or_missing_stops_the_start_naming_it`, `sigkill_during_artifact_writes_never_leaves_a_record_without_a_complete_file` and `a_query_running_at_sigkill_is_interrupted_once_at_the_next_start_and_never_run_again`, which also reads the earlier artifact by pages with the same content and lists the directory (`tests/recovery.rs`).

Export and restore (AC-10):

- `an_export_under_concurrent_writes_restores_into_a_daemon_with_the_same_state` (`tests/export.rs`): an export taken while a daemon keeps committing workspaces, sessions and queries and deleting artifacts, restored into a new state directory on which a new daemon reports the same workspaces, sessions and events with the same IDs and sequence numbers up to the export point and serves every exported artifact by pages with the same rows.
- `export_refuses_a_destination_that_is_not_an_empty_directory`, `restore_refuses_a_state_directory_that_is_not_empty`, `an_export_whose_recorded_artifact_file_is_gone_fails_and_leaves_nothing` (every attempt finds the file gone and the export gives up after `EXPORT_ATTEMPTS`) and `a_restore_of_an_export_without_an_artifact_file_fails_and_leaves_nothing` (`tests/export.rs`).
  Whether a given run of the concurrent export test needed a second attempt is not asserted; the retry path is exercised deterministically only by the test where the file is always gone.
- `an_export_holds_no_marker_password_no_local_token_and_no_secret_item` (`tests/queries_postgres.rs`): every byte of every file of an export taken with a PostgreSQL source registered with the fixture reader's password holds neither that password, plain or percent-encoded, nor the local token, and the export holds no secret item.
- `help_lists_the_commands_and_documents_the_state_directory_on_stdout` (`tests/noetaxisd.rs`) lists `export` and `restore`.

No secret in a record, artifact or event:

- `the_marker_password_is_in_no_query_record_artifact_event_error_or_log` (`tests/queries_postgres.rs`).

The `arrow-ipc` functions relied on, read in the source of `arrow-ipc` 60.2.0, and the `std` and Tokio facts are in [technology-evaluation.md](../architecture/technology-evaluation.md), "The query milestone: Arrow IPC artifacts and signals".
