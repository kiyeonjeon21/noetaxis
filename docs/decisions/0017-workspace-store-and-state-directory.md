# ADR 0017: Workspace store and state directory

Status: Accepted (2026-12-17)

## Context

[ADR 0005](0005-sqlite-wal-persistence.md) chose SQLite in WAL mode for the workspace metadata of the execution host and left the schema, the migration mechanism and every WAL property to Phase 4, each stated as not verified.
[ADR 0006](0006-workspace-session-block-identity.md) fixed that the daemon mints the identity of workspaces, sessions and blocks and left their persistence schema open.
[ADR 0016](0016-daemon-crate-boundary-and-process-model.md) created the `noetaxis-daemon` crate and its binary `noetaxisd`, which until this milestone answered only `--help` and `--version`.

This milestone gives `noetaxisd` a state directory and a workspace store inside that crate.
The store keeps workspaces, sessions, blocks and their events under daemon-minted IDs ([ADR 0018](0018-identity-format-and-event-sequence.md)), and `noetaxisd` gains a foreground run, a command that prints its state directory, workspace and session commands and an online backup.
No listener, protocol or network client exists yet.

Constraints that shape the choice:

- The workspace links one SQLite: `rusqlite` 0.44.0 with `bundled` SQLite 3.55.0, whose `libsqlite3-sys` declares `links = "sqlite3"` ([technology-evaluation.md](../architecture/technology-evaluation.md) section 4).
- `noetaxis-core` gains no store, session or daemon concern, and its manifest does not change (ADR 0016).
- The core's graph store (`crates/noetaxis-core/src/graph/store.rs`, [ADR 0013](0013-data-context-graph-model-and-storage.md)) already uses numbered migrations, a version read before any write and a refusal of a newer file; it sits behind the core's `graph-store` feature, which the daemon does not enable, so the daemon follows its shape without sharing its code.
- No production code may panic, use `unsafe` or suppress a lint, and the daemon's `src/` holds no call that blocks an async runtime thread.

The module documentation of `crates/noetaxis-daemon/src/store.rs`, `src/store/migrations.rs` and `src/state_dir.rs` is the specification; this record states the decisions behind it and what the tests showed.

## Alternatives

### Where the store lives

- **A module of `noetaxis-core`, next to the graph store.**
  The core would gain a daemon concern, which ADR 0016 rules out.
  Rejected.
- **A new crate for the store.**
  No criterion of [ADR 0002](0002-initial-crate-boundaries.md) holds: the daemon is its only consumer.
  Rejected.
- **Modules of `noetaxis-daemon`: `state_dir`, `id`, `store` and `control`.**
  This is the chosen option.

### How the store is called

- **An async store on Tokio, with every SQLite call in `spawn_blocking`.**
  Nothing async calls the store in this milestone: the foreground run and the commands are plain threads and processes.
  Rejected until an async caller exists.
- **A synchronous store on `std` and `rusqlite`.**
  This is the chosen option; an async caller of a later milestone reaches it from a blocking thread, as the execution host does with connectors.

### The `synchronous` setting

- **`NORMAL`.**
  In WAL mode a commit then writes the WAL without syncing it; the WAL is synced only at checkpoints (`sqlite3.c`, the comment at lines 60889 to 60899).
  A commit survives the process dying but can be lost when the operating system or the host goes down before the next checkpoint.
  Rejected: a commit acknowledged to a person or a client must not depend on a later checkpoint.
- **`EXTRA`.**
  It adds a directory sync after a rollback journal is deleted (`sqlite3.c`, the comment at lines 63990 to 63993), which WAL mode does not use.
  Rejected as no gain over `FULL` in WAL mode.
- **`FULL`.**
  This is the chosen option.

### Backup

- **Copying the database file.**
  A copy taken while the WAL holds commits misses them, and one taken during a checkpoint can be torn.
  Rejected.
- **The SQLite online backup API, through the `backup` feature of `rusqlite`.**
  It would enable one more `rusqlite` feature for what one SQL statement does.
  Rejected.
- **`VACUUM INTO` from a read-only connection.**
  This is the chosen option.

### Keeping two daemons off one state directory

- **A PID file.**
  A daemon killed with SIGKILL leaves it behind, and a stale PID can name another process.
  Rejected.
- **SQLite's own locks.**
  They serialize writes but do not keep a second daemon from starting.
  Rejected.
- **An exclusive advisory lock on a lock file, held for the life of the process.**
  This is the chosen option.

## Choice

### State directory

`noetaxisd` keeps everything in one state directory, chosen in this order, first match wins (`state_dir::resolve`):

1. the global flag `--state-dir <DIR>`, which may stand before or after the command;
2. the environment variable `NOETAXIS_STATE_DIR`;
3. the platform default: `$HOME/Library/Application Support/noetaxis` on macOS, and on Linux and other Unix systems `$XDG_STATE_HOME/noetaxis`, else `$HOME/.local/state/noetaxis`.

An empty variable counts as absent, and so does an `XDG_STATE_HOME` that is not an absolute path, as the XDG Base Directory specification asks.
An empty flag is refused, and a default that needs an unset or empty `HOME` is a structured error that names the flag and the variable.
`noetaxisd state-dir` prints the resolved path and exits 0 without creating anything or starting a daemon, and `noetaxisd --help` documents the flag, the variable and both platform defaults.

The directory is created with its missing parents and mode 0700, and every file the daemon creates in it with mode 0600.
The mode is set again after creation, so a permissive umask cannot widen it, and an existing directory or file with a wider mode is narrowed.
The database file is created with mode 0600 before SQLite opens it, so the `-wal` and `-shm` files SQLite creates beside it get the same mode: SQLite's Unix VFS creates a WAL or journal file with the permissions of its database file (`sqlite3.c`, the comment at lines 48354 to 48368) and the shared memory file with them too (line 46951).
After migration the store narrows `-wal` and `-shm` to 0600 again when they exist.

| Path in the state directory | What it is | Mode |
| --- | --- | --- |
| (the directory) | The state directory | 0700 |
| `store.sqlite3` | The workspace store (`store::DATABASE_FILE`) | 0600 |
| `store.sqlite3-wal`, `store.sqlite3-shm` | SQLite's WAL and shared memory files, while a connection is open | 0600 |
| `noetaxisd.lock` | The daemon lock (`state_dir::LOCK_FILE`), left in place after the daemon ends | 0600 |

### The lock

`noetaxisd run` takes an exclusive lock on `noetaxisd.lock` with `std::fs::File::try_lock` before it opens the store, and holds it for the life of the process.
On Unix that call is `flock` with `LOCK_EX` and `LOCK_NB`, and the lock is released when the file is closed (the `std` documentation of `File::try_lock`, stable since Rust 1.89.0), so the kernel releases it when the process ends, however it ends, SIGKILL included.
A second `noetaxisd run` on a held state directory fails at once, without waiting, exits with status 1 and prints one line, `error: another noetaxisd holds the state directory <DIR>`, while the first keeps running.
The lock is advisory: it keeps a second daemon off the state directory and nothing else.
Whether it holds on a network filesystem is not verified.

### The cross-process rule

Only one foreground daemon runs per state directory.
The administrative commands, `workspace`, `session` and `backup`, do not take the daemon lock: each opens the store of the state directory in its own process and works beside a running daemon.
Their writes and the daemon's are serialized by SQLite's write lock, which every write takes at its start (`BEGIN IMMEDIATE`), and a write that finds it held waits up to the busy timeout, `BUSY_TIMEOUT` (5 s), before it fails.
So writes from several processes stay atomic and keep each workspace's event sequence without a gap or a duplicate ([ADR 0018](0018-identity-format-and-event-sequence.md)).
A running daemon does not learn of a write another process made until it reads the store again; the milestone that broadcasts events to clients will route these writes through the daemon.

### Opening the store

`Store::open(state_dir)` creates the state directory and the database file as above, then opens a writer connection and:

1. disables SQLite's checkpoint on close, so that nothing is written before the version is known, not even the checkpoint SQLite runs when the last connection to a WAL database closes;
2. reads the recorded schema version, the highest `version` in `schema_migrations`, or 0 when that table does not exist;
3. refuses a version newer than `SCHEMA_VERSION`, and refuses a database at version 0 that already holds any schema object, since it is not a store;
4. enables the checkpoint on close again and sets every connection setting explicitly;
5. applies each missing migration step.

It then opens a second, read-only connection for reads.

The settings of the writer connection:

| Setting | Value | Why |
| --- | --- | --- |
| `journal_mode` | `wal`, checked as read back | Readers proceed while one writer commits ([ADR 0005](0005-sqlite-wal-persistence.md)) |
| `synchronous` | `FULL` (read back as 2, `SYNCHRONOUS_FULL`) | See "Synchronous" below |
| `foreign_keys` | `ON` | Every reference between entities, and every entity's reference to the ID ledger, is enforced |
| busy timeout | `BUSY_TIMEOUT`, 5 s | A write waits for another connection's write instead of failing at once |
| `wal_autocheckpoint` | `WAL_AUTOCHECKPOINT_PAGES`, 1000 pages | Set explicitly rather than inherited from the build |
| `journal_size_limit` | `JOURNAL_SIZE_LIMIT_BYTES`, 8 MiB | The size SQLite truncates the WAL file to when it restarts it |

### Synchronous

`synchronous` is `FULL`: in WAL mode every commit syncs the WAL file before it returns.
In SQLite 3.55.0 the commit sync flags of a WAL connection are set only when `synchronous` is `FULL` or higher (`sqlite3.c`, lines 63988 and 64011 to 64014), and a commit syncs the WAL only when they are set (lines 72543 to 72560).
So an acknowledged commit does not depend on a later checkpoint.
The cost is one sync per commit; the store commits once per user or client action, not per row of a result.
The store does not set `PRAGMA fullfsync`, so on macOS SQLite syncs with `fsync` rather than `fcntl(F_FULLFSYNC)` (`sqlite3.c`, lines 45733 to 45738).
That a committed transaction survives a host power loss is not verified, on either platform.

### Schema and migrations

The schema is a list of numbered steps, `MIGRATIONS` in `src/store/migrations.rs`, numbered from 1 without a gap; the version of the last step is `SCHEMA_VERSION`, the version this binary writes and the newest it opens.
A step is never edited once released: a schema change is a new step with the next version.
Each missing step runs in its own `BEGIN IMMEDIATE` transaction, which reads the version again, skips the step when another connection applied it meanwhile, refuses a version that became newer, runs the step's statements and inserts `(version, applied_at)` into `schema_migrations` in the same transaction, then commits.
So a step is applied and recorded together or not at all, and a reopened store applies nothing more.

Version 1 creates, all as `STRICT` tables with times in Unix milliseconds:

| Table | Holds | Used in this milestone |
| --- | --- | --- |
| `schema_migrations` | One row per applied step, with when it was applied | Yes |
| `minted_ids` | Every ID the daemon minted, with its kind; triggers refuse an update or a delete ([ADR 0018](0018-identity-format-and-event-sequence.md)) | Yes |
| `workspaces` | Name, times and `last_seq`, the sequence number of the workspace's latest event | Yes |
| `sessions` | Workspace, `open` or `closed`, and when it closed; a trigger keeps a session in its workspace | Yes |
| `blocks` | Workspace, session, a type (`sql` or `table`) a trigger keeps fixed, a lifecycle state, a version and the configuration as JSON | Yes, at the store level |
| `events` | One per state transition, numbered per workspace by `seq`, unique per workspace; a trigger refuses an update | Yes |
| `sources` | Registered sources | No |
| `queries` | Queries with `execution_state` (`queued`, `running`, `completed`, `failed`, `cancelled` or `interrupted`) | No |
| `artifacts` | Artifact references, whose files live outside the database | No |
| `devices`, `enrollment_tokens` | Enrolled devices and enrollment tokens, the latter stored only as a hash | No |

The tables marked "No" exist so that the first schema already holds every entity ADR 0005 names; the milestones that use them may change them only through new steps.

### Newer versions

A database that records a version newer than `SCHEMA_VERSION` is refused with `StoreError::NewerVersion`, which names the file, the version found and the version supported: `store <FILE> has schema version <FOUND>, newer than version <SUPPORTED> that this noetaxisd supports; use a newer noetaxisd`.
The refusal comes before any write, so the file's bytes are unchanged and no `-wal` file is left behind.
`noetaxisd run` on such a state directory exits with status 1 and prints that message as one `error:` line on stderr, and nothing on stdout.

### Writes and the single writer

A `Store` holds one writer connection and one read-only connection, each behind its own `Mutex`.
The foreground daemon shares one `Store` between its threads, so in one process all writes go through one connection, one at a time, and a read never waits for a write of the same store.
Every write is one `BEGIN IMMEDIATE` transaction on the writer connection that mints the IDs it needs into the ledger, changes the state, adds one to the workspace's `last_seq` and inserts exactly one event with that number, then commits.
A write that changes nothing, such as a rename to the name a workspace already has, commits nothing and records no event.
A write that fails at any point before its commit, its event included, rolls back as a whole, so no event exists without its committed transition and no committed transition lacks its event.
Every read runs in one read transaction of the read-only connection, so it sees one committed state.

### Checkpoints and the WAL bound

Besides SQLite's passive autocheckpoint, a write that leaves the WAL file larger than `WAL_TRUNCATE_THRESHOLD_BYTES` (4 MiB) attempts `PRAGMA wal_checkpoint(TRUNCATE)` with a busy timeout of zero.
When a reader still uses the WAL, the attempt gives up at once instead of stalling the writer, the write stays committed, and a later write tries again.
The stated bound is `WAL_SIZE_BOUND_BYTES`, equal to `JOURNAL_SIZE_LIMIT_BYTES`, 8 MiB (8,388,608 bytes): after a write made while no reader holds an old snapshot, the WAL file is at most that size.
While a reader holds an old snapshot, the WAL grows by what is committed meanwhile, and it shrinks back after the reader releases it: when SQLite restarts the WAL, the first commit after the restart truncates the file to `journal_size_limit`, or to the size of that commit if it is larger (`sqlite3.c`, lines 72564 to 72575).
When the last connection closes, SQLite checkpoints the WAL and removes it (`sqlite3.c`, lines 70859 to 70863).

### Backup and restore

`noetaxisd backup <DEST>` opens the store and calls `Store::backup`, which works beside a running daemon:

1. it creates `DEST` with mode 0600, or uses an existing empty file and narrows it to 0600, and refuses an existing file with content, leaving it as it was;
2. it runs `VACUUM INTO` from a new read-only connection of its own;
3. it removes the file again if the copy fails, so a failed backup leaves nothing that could be taken for one;
4. it syncs the file, then prints `ok <DEST>`.

`VACUUM INTO` reads the source in a read transaction, not the exclusive one a plain `VACUUM` takes (`sqlite3.c`, line 166113), so it neither blocks nor waits for the daemon's writes.
The copy holds every write committed before it started and none committed after.
SQLite refuses an output file that is not empty (lines 166077 to 166084), which is why `DEST` is created empty, and lets a read-only connection create and write the output (lines 166025 to 166027).
To restore, copy the backup as `store.sqlite3` into an empty state directory and start `noetaxisd run` on it, or run any command on it; it opens as a store with the same IDs and sequence numbers.
This is a backup of the store only; a portable workspace export with artifact files is a later milestone.
That export is `noetaxisd export` and `noetaxisd restore`, decided in [ADR 0023](0023-artifact-storage-and-portable-export.md).

### The foreground run and its control input

`noetaxisd run` creates the state directory, takes the lock, opens and migrates the store, and only then prints one readiness line on stdout and flushes it:

```text
noetaxisd ready state-dir=<DIR>
```

It then runs until it is terminated; it has no signal handling yet, so SIGTERM and SIGINT end it as SIGKILL does, which the store and the lock are built to survive.
[ADR 0024](0024-execution-states-recovery-and-shutdown.md) later adds a graceful shutdown on SIGTERM and SIGINT.
While it runs, it reads one command per line on its standard input, a local pipe of the process that started it, on a plain thread, and answers each on stdout after the store returned:

```text
workspace create <NAME>          ok <WORKSPACE_ID> seq=<N>
workspace rename <ID> <NAME>     ok <WORKSPACE_ID> seq=<N>, or ok <ID> unchanged
session create <WORKSPACE_ID>    ok <SESSION_ID> seq=<N>
session close <ID>               ok <SESSION_ID> seq=<N>
anything that fails              error: <MESSAGE>
```

`seq` is the sequence number of the event the command committed.
A blank line gets no answer, and the end of stdin does not stop the daemon.
This input is not a listener and not the session protocol: it exists so that a test, or a person, can have the running daemon itself commit and acknowledge writes, which is what the SIGKILL test needs.
The milestone that defines the session protocol decides whether it stays.

The administrative commands print the same answers: `workspace create|list|rename|show` and `session create|list|close`.
Each failure, such as an unknown workspace or session, a closed session closed again, an empty name or an ID of the wrong kind, is one `error:` line on stderr with exit status 1.
A bare `noetaxisd` still prints its help and starts nothing, and an unknown flag is still a usage error with exit status 2.

## Trade-offs

`synchronous=FULL` costs one sync per commit, which the store's rate of one commit per action makes cheap, in exchange for not depending on a checkpoint for durability.
One writer connection per process serializes all writes of the daemon; the store's writes are small, and SQLite allows one writer at a time anyway.
Letting the administrative commands write beside the daemon keeps them usable without a protocol, at the cost that the daemon does not see their writes until it reads, and that two processes contend for SQLite's write lock with a 5 s busy timeout.
The truncating checkpoint gives up when a reader holds the WAL, so a reader that never releases its snapshot lets the WAL grow; the store's own reads are short transactions.
Creating the schema of every entity in version 1 means later milestones change unused tables through migrations instead of designing them from scratch.
`VACUUM INTO` writes a compacted copy rather than a page-for-page one, which takes longer than copying pages for a large store.

## Limitations

- Host power loss: that a committed transaction survives it is not verified, and `PRAGMA fullfsync` is not set on macOS.
- The lock and SQLite's WAL mode on a network filesystem are not verified; the state directory is meant to be on a local filesystem.
- The store and the state directory are Unix only: they use `std::os::unix` modes, and Windows is not a target.
- The daemon has no graceful shutdown: SIGTERM and SIGINT end it without closing the store, which then recovers as after a crash.
- The `sources`, `queries`, `artifacts`, `devices` and `enrollment_tokens` tables exist and are unused.
  [ADR 0025](0025-remote-transport-and-device-authentication.md) later puts the `devices` and `enrollment_tokens` tables to use, with the secret digest column of migration step 5.
- Events are kept forever; no retention policy exists yet.
- The WAL bound holds after a write made while no reader holds an old snapshot; while one does, the WAL is unbounded.

## Reversibility

The store is new, and no release has shipped a database, so its schema and settings can still change freely; once a release ships, a schema change is a new migration step, and steps are never edited.
`synchronous`, the checkpoint thresholds and the busy timeout are constants of `src/store.rs` set on every open, so changing one is a code change that every store picks up on its next open.
Moving the administrative commands behind the daemon later changes who writes, not what is written.
Replacing `VACUUM INTO` with the online backup API would enable the `backup` feature of `rusqlite` in the daemon's manifest and change `Store::backup` only.

## Results

Each WAL property ADR 0005 left to validate, with the test that covers it and its outcome.
Every test below passes under `cargo test -p noetaxis-daemon`, run on macOS on 2026-12-17; on Linux they run in the workspace `Test` step of CI.

| Property | Test | Outcome |
| --- | --- | --- |
| A reader proceeds and keeps a consistent snapshot during a write burst, and no commit waits for it | `a_long_reader_keeps_its_snapshot_while_a_burst_of_event_commits_proceeds` in `crates/noetaxis-daemon/tests/store_wal.rs` | Passes: a read transaction holds its snapshot through 600 event commits that push the WAL past the truncate threshold, every commit takes less than the busy timeout, and a new read sees the whole burst |
| A committed transaction survives `kill -9` of a real `noetaxisd` | `commits_of_a_daemon_survive_its_sigkill_and_a_restart_shows_them_unchanged` in `crates/noetaxis-daemon/tests/process.rs` | Passes: the `noetaxisd run` process that committed and acknowledged workspaces, sessions and their events is killed with SIGKILL while its store is open and its WAL holds the commits, a new `noetaxisd run` starts on the same state directory without cleanup, and every acknowledged workspace, session and event is there with the same IDs and sequence numbers, which then continue |
| An interrupted write leaves the last committed state | `abandoned_and_failed_transactions_leave_the_last_committed_state` and `a_write_transaction_cut_off_by_sigkill_leaves_the_last_committed_state` in `crates/noetaxis-daemon/tests/store_wal.rs`, with `a_write_failed_after_its_event_leaves_neither_state_nor_event` in `crates/noetaxis-daemon/tests/store.rs` | Passes: a write failed after its event, a write whose thread panicked inside its transaction, and a transaction left open by a connection that closed each leave exactly the last committed state, also after a reopen, and the next event takes the next number; a second process that holds an immediate write transaction open, with more than 8 MiB of its uncommitted pages spilled into the WAL, is killed with SIGKILL while no other connection has the store open, and the next `Store::open` recovers from the files left behind to exactly the last committed state, without the uncommitted table, and the next event takes the next number |
| WAL growth is bounded over a long burst | `the_wal_stays_within_its_bound_after_a_long_burst_with_an_intermittent_reader` in `crates/noetaxis-daemon/tests/store_wal.rs` | Passes: after 3,000 event commits with a reader taking snapshots meanwhile, and writes after the reader is gone, the WAL file is at most `WAL_SIZE_BOUND_BYTES` (8 MiB) |
| Backup and restore | `a_backup_taken_under_concurrent_writes_restores_in_a_fresh_state_directory` in `crates/noetaxis-daemon/tests/store_wal.rs`, and `an_online_backup_taken_while_the_daemon_commits_restores_with_the_same_ids_and_seqs` in `crates/noetaxis-daemon/tests/process.rs` | Passes: a backup taken while another thread, or the running daemon, commits opens as the store of a fresh state directory, including under a new `noetaxisd run`, with every workspace, session and event committed before it began, same IDs and sequence numbers, and the daemon keeps running and committing during and after it |
| Host power loss | none | Not verified |

The other properties of this record and their tests:

- Migrations, settings and refusals, in `crates/noetaxis-daemon/tests/store_migrations.rs`: `a_fresh_store_applies_and_records_every_step`, `reopening_applies_nothing_more`, `an_older_database_is_migrated_forward`, `every_entity_table_exists_after_migration`, `the_queries_table_has_an_execution_state`, `the_store_is_in_wal_mode_with_full_synchronous_and_explicit_settings`, `the_state_directory_is_0700_and_the_database_files_0600`, `an_existing_permissive_database_file_is_narrowed_to_0600`, `a_newer_database_is_refused_with_found_and_supported_versions_and_unchanged_bytes` and `a_database_without_a_store_schema_is_refused_unchanged`.
- The state directory and the lock, in `crates/noetaxis-daemon/tests/state_dir.rs`: the flag, the variable, the flag winning over the variable, empty values, the macOS and Linux defaults, the default without `HOME`, owner-only modes, `the_lock_is_exclusive_and_names_the_state_directory` and `the_lock_is_released_when_dropped`.
- The binary, in `crates/noetaxis-daemon/tests/noetaxisd.rs`: the help with the commands, the flag, the variable and both defaults, `--version`, the bare run, the unknown flag with status 2, and `state-dir` with the flag, the variable, both and neither.
- The real process, in `crates/noetaxis-daemon/tests/process.rs`: `readiness_comes_only_after_the_store_is_migrated_and_locked`, `a_second_daemon_on_a_held_state_directory_exits_with_one_error_line`, `run_refuses_a_newer_schema_store_with_one_error_line_and_unchanged_bytes`, `state_files_are_owner_only_under_a_permissive_umask` (the daemon and the backup command started under umask 000) and `workspace_and_session_commands_work_end_to_end_and_persist_across_processes`.
- Writes, events and in-process concurrency, in `crates/noetaxis-daemon/tests/store.rs`: `every_transition_writes_exactly_one_event_with_the_next_sequence_number`, `each_workspace_has_its_own_sequence_that_continues_across_a_reopen` and `concurrent_writers_never_duplicate_or_skip_a_sequence_number`.

The process tests spawn `env!("CARGO_BIN_EXE_noetaxisd")`, wait on the readiness line and on each acknowledgment with a deadline, never on a fixed sleep, and keep every state directory under `CARGO_TARGET_TMPDIR`.
Every store, WAL and process test takes a scratch path of its own, named after the test, the process ID, the time and a counter (`crates/noetaxis-daemon/tests/scratch_support/mod.rs`), so these tests pass when several runs of the daemon test binaries run at once.

## Evidence

- The code: `crates/noetaxis-daemon/src/state_dir.rs`, `src/store.rs`, `src/store/migrations.rs`, `src/store/records.rs`, `src/control.rs` and `src/main.rs`; their module documentation is the specification.
- The tests named in "Results", all in `cargo test -p noetaxis-daemon`.
- SQLite 3.55.0 source, `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/libsqlite3-sys-0.41.0/sqlite3/sqlite3.c`, read on 2026-12-17: the WAL sync flags (lines 60889 to 60899, 63988, 64011 to 64014 and 72543 to 72560), `EXTRA` (lines 63990 to 63993), `F_FULLFSYNC` (lines 45733 to 45738), the WAL size limit on restart (lines 72564 to 72575), the WAL removed on the last close (lines 70859 to 70863), the permissions of WAL and shared memory files (lines 48354 to 48368 and 46951), and `VACUUM INTO` (lines 166025 to 166027, 166077 to 166084 and 166113).
- `rusqlite` 0.44.0 source: `set_db_config` and `DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE` are in the `config` module, which no feature gates (`rusqlite-0.44.0/src/config.rs`, lines 28 and 126; `src/lib.rs`, line 120), so the daemon enables no `rusqlite` feature beyond the workspace pin.
- The `std` documentation of `File::try_lock` shipped with the local toolchain (rustc 1.94.1): stable since 1.89.0, `flock` with `LOCK_EX` and `LOCK_NB` on Unix, released when the file is closed.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 12: the crates and behaviors this milestone added, with what was verified for each.
- [ADR 0005](0005-sqlite-wal-persistence.md), whose properties "Results" validates, and [ADR 0016](0016-daemon-crate-boundary-and-process-model.md), the crate this store lives in.
