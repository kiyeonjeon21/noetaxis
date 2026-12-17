# ADR 0016: Daemon crate boundary and process model

Status: Accepted (2026-12-17)

## Context

Phase 4 of [master-prompt.md](../master-prompt.md) section 27 asks for an execution host daemon, workspaces and sessions, event persistence, protocol negotiation, snapshots and replay, artifact references, client reconnect and authentication, and section 13 names the daemon executable `noetaxisd`.
Its first milestone adds no session, protocol or network surface yet.
It adds the part every later milestone stands on: a daemon crate whose execution module runs a routed read-only query through the existing router and connectors for async callers, streams the Arrow batches, cancels a query, and bounds how many queries run at once.

The core was built for a synchronous caller.
`Connector` and `Connection` are synchronous traits ([ADR 0004](0004-connector-strategy-adbc-deferred.md)), and `Connection::execute` returns a `RecordBatchStream` that borrows the connection it came from, so a stream and its connection live and die together.
`noetaxis_core::route` picks the engine of a set of sources and does no I/O ([ADR 0008](0008-execution-routing.md)).
`Connection::cancel_handle` returns a `CancelHandle`, a clonable function that interrupts the running statement from another thread.
On SQLite an interrupt that arrives while no statement runs is a no-op (`cancel_before_any_query_does_not_affect_the_next_query` in `crates/noetaxis-core/tests/sqlite_query.rs`), and the PostgreSQL `CancelHandle` blocks its caller while it sends the request over the network, up to 10 seconds ([ADR 0009](0009-postgresql-connector.md), "Cancellation").
The PostgreSQL connector drives its driver on a dedicated thread with a runtime of its own, and ADR 0009 asked async callers to call it from a blocking task such as Tokio's `spawn_blocking`, but no test did so.

A daemon, by contrast, is an async program: it will serve many clients on one Tokio runtime, and a synchronous connector call on one of its worker threads would stall every other task on that thread.
[ADR 0002](0002-initial-crate-boundaries.md) splits a crate out only when one of five criteria holds, and forbids placeholder crates.
The master prompt's long-term layout (section 23) lists both `noetaxis-daemon` and `noetaxis-protocol`, as a target and not an instruction.

This record decides which Phase 4 crates exist and when, where the minimal client lives, how blocking connector work runs off the async threads, how cancellation reaches a running statement, how the concurrency limits and the queued state work, and how the new crate is built and tested, locally and in CI.

## Alternatives

### Where the execution host lives

- **A module of `noetaxis-core`.**
  The core would need an async runtime with a multi-thread scheduler and synchronization primitives in its public API.
  Every consumer of the core, the CLI and any later FFI layer included, would then link Tokio's scheduler, and the core's default build, which links no engine and no runtime, would lose that property or need one more feature.
  Rejected: the master prompt keeps the core embeddable without the daemon (section 5), and ADR 0002's first criterion exists for exactly this.
- **Async connectors in the core.**
  The connectors would expose `async fn` methods, and the daemon would await them directly.
  SQLite and DuckDB have no async API, so they would still need a blocking thread underneath, the CLI would need a runtime to call any connector, and the PostgreSQL connector would change its threading again.
  Rejected; it is also a non-goal of this milestone.
- **A module of `noetaxis-cli`.**
  The CLI is a binary crate, so nothing else can depend on it, and the daemon would inherit its argument parsing and output code.
  Rejected.
- **A new crate `noetaxis-daemon` on top of the core.**
  This is the chosen option.

### Where the minimal client lives

- **A separate binary in a client crate.**
  A thin client binary would build without any engine.
  It would be one more crate whose only content, for now, would be a handful of subcommands, and no ADR 0002 criterion holds for it until a client must build where the engines cannot, which is a platform boundary no target has shown yet.
  Rejected for now.
- **A second binary of `noetaxis-daemon`.**
  The client would build with every server dependency the daemon gains in later milestones, such as its listener and transport crates.
  Rejected.
- **Subcommands of `noetaxis`.**
  This is the chosen option.

### How connector work reaches a thread that may block

- **A connector call in an `async fn`.**
  It would block a worker thread of the runtime.
  Rejected.
- **`block_on` inside the daemon.**
  Tokio refuses `block_on` on a thread that drives a runtime, with the panic "Cannot start a runtime from within a runtime" (`tokio-1.54.2/src/runtime/context/runtime.rs`, line 69).
  Rejected.
- **A dedicated OS thread per execution, spawned with `std::thread`.**
  It would work, but every execution would pay a thread spawn, nothing would bound or reuse the threads, and an execution could not be counted against Tokio's blocking pool.
  Rejected.
- **One `spawn_blocking` closure per execution that owns its connection and stream.**
  This is the chosen option.

### How the result reaches the caller

- **Collecting every batch before returning.**
  Memory would grow with the result, and a caller could not stop a large result early.
  Rejected.
- **An unbounded channel.**
  A slow caller would let the engine run ahead and fill memory.
  Rejected.
- **A bounded channel, with the producer waiting while it is full.**
  This is the chosen option.

## Choice

### Phase 4 crates

| Crate | ADR 0002 criterion | Created by |
| --- | --- | --- |
| `noetaxis-daemon` | 1, a second consumer of the core: the daemon needs the core and its connectors, plus an async runtime now and network dependencies later, which must reach neither the core nor the CLI | this milestone |
| `noetaxis-protocol` | 3, an independent version: the session protocol is versioned on its own and shared by the daemon and every client, the `noetaxis` CLI and later the Apple clients through their bindings | the Phase 4 milestone that defines the session protocol |

ADR 0002 itself names a daemon as the example of its first criterion; here the separation also runs the other way, since what the daemon adds must stay out of the core and the CLI.
`noetaxis-protocol` is decided here and not created: it would be empty in this milestone, and ADR 0002 and the roadmap forbid an empty crate.
No other crate is created or planned by this record; a later crate needs its own criterion.

`noetaxis-daemon` is a library and a binary, `noetaxisd`.
The library holds what the daemon adds on top of the core, today the module `execution`, so its tests and a later in-process consumer reach it without a process.
The dependency direction is one way: the daemon depends on `noetaxis-core`, and neither `noetaxis-core` nor `noetaxis-cli` depends on the daemon.

`noetaxis-core` gains no daemon, session, network or async-runtime concern in this milestone or because of this crate: its manifest, its features and the crates its `postgres` build resolves are unchanged, and its default build still links no engine and no runtime.

### The minimal client

The minimal client of a later Phase 4 milestone is a group of subcommands of the existing `noetaxis` binary, named by that milestone.
`noetaxis` is already the one command a person or an agent runs, and its existing commands keep running in process without a daemon.
The client subcommands depend on `noetaxis-protocol` and on the client side of the transport the protocol milestone chooses, never on `noetaxis-daemon`.
So the CLI's dependencies grow by the protocol crate and a client transport, and none of the daemon's server, session or store dependencies reach it.
The CLI already links Tokio through the core's `postgres` feature; its own code names no Tokio item today, and the client will be the first CLI code that does.

### The process model

The module documentation of `crates/noetaxis-daemon/src/execution.rs` is the specification; this section records the decisions behind it.

- **The host.**
  `ExecutionHost::new(Limits, Handle)` makes a host on the Tokio runtime of the handle, which runs the admission of queued executions and owns the blocking threads.
  Cloning the host shares its limits.
  `ExecutionHost::submit(QueryRequest)` returns an `Execution` at once; a `QueryRequest` holds the sources as `SourceConfig` values, the SQL and the `QueryOptions`.
  A PostgreSQL source is a `SourceConfig` whose location holds no password and whose credential is a redacted `Secret`, opened with `Connector::from_configs`, so the daemon never parses a URL.
- **One blocking closure per execution.**
  Every connector call of an execution, routing with `noetaxis_core::route`, building the connector of the routed `Engine` with `Connector::from_configs`, `connect`, `cancel_handle`, `execute` and reading every batch, runs inside one `tokio::task::spawn_blocking` closure.
  The connection and its stream are created, used and dropped on that one thread and never cross a thread, which the borrow of the stream on its connection requires anyway.
  The `CancelHandle` may block (PostgreSQL), so it is also called on a blocking thread, never on a worker thread.
  The crate's production code calls no `block_on` and makes no connector call in an `async fn` body.
  Tokio's `spawn_blocking` runs a closure on a thread of the runtime's blocking pool, up to 512 threads by default, and cannot abort a closure that has started (`tokio-1.54.2/src/task/blocking.rs`, lines 83 to 89 and 106 to 110; `tokio-1.54.2/src/runtime/builder.rs`, line 324); so a running execution is stopped through the engine, never by aborting its task.
- **The hand-off.**
  Batches reach the caller through a bounded `tokio::sync::mpsc` channel of `HANDOFF_BATCHES` (2) batches.
  The closure sends with `blocking_send`, which waits while the channel is full, so a slow caller holds back the engine and an execution holds at most two batches of `QueryOptions::max_batch_rows` rows in the channel.
  `blocking_send` panics on a thread that drives a runtime (`tokio-1.54.2/src/sync/mpsc/bounded.rs`, lines 1015 to 1017, and `src/future/block_on.rs`, lines 4 to 11), so every test that streams a result also shows the producer runs on a blocking thread.
  The result schema is published before the first batch.
- **The state.**
  A `tokio::sync::watch` channel holds the `ExecutionState` and the schema.
  The states are `Queued`, `Running` and the terminal `Completed`, `Failed(Arc<Error>)` and `Cancelled`; an execution moves forward only and never leaves a terminal state.
  Callers read `Execution::state`, or await `started`, `finished`, `schema` and `next_batch`.
  Routing, opening and query errors pass through unchanged as `noetaxis_core::Error`, shared by the state and the stream behind one `Arc`.
  A connector that panics, or a runtime that shuts down before the execution ended, ends it `Failed` with a fixed message that holds no panic payload, so no caller waits forever and no credential can leak through a payload.
- **Cancellation.**
  `ExecutionCancel` is a clonable handle of one execution, `Send` and `Sync`; `Execution::cancel`, `ExecutionCancel::cancel` and dropping the `Execution` all cancel it.
  Cancelling sets a sticky flag in a `watch` channel and closes the receiving end of the hand-off, and returns without waiting.
  A queued execution then ends `Cancelled` without ever opening a source.
  A producer waiting on a full hand-off is woken, because closing the receiver closes the channel's semaphore, which wakes every waiter (`tokio-1.54.2/src/sync/mpsc/chan.rs`, lines 262 to 273, and `src/sync/batch_semaphore.rs`, lines 249 to 274).
  The closure checks the flag before `connect` and again after it published the connector's `CancelHandle`, so a cancel that came before the statement started stops it there.
  A statement already in the engine is interrupted by a supervisor task that calls the `CancelHandle` on a blocking thread, then again every `CANCEL_INTERVAL` (10 ms), until the execution ends.
  The interrupt is repeated because a single one can be lost: on SQLite an interrupt that arrives between the moment the handle is published and the moment the statement starts is a no-op, and the core's cancel tests repeat it for the same reason.
  Each execution opens its own connection, so a repeated interrupt can never reach another execution's statement.
  Only the engine's own `Error::Cancelled` after a cancel becomes `Cancelled`; a statement that fails for another reason, such as `Error::Timeout`, `Error::RowLimit` or `Error::ReadOnly`, ends `Failed` with that error even when it was cancelled meanwhile, and the stream of a cancelled execution ends with `Error::Cancelled`.

### Limits and the queued state

- `Limits::new(per_daemon, per_source)` takes two `NonZeroUsize` values, so a zero limit, which would queue every execution forever, cannot be written; a doc test in `src/execution.rs` shows `Limits::new(0, 1)` does not compile.
  The defaults are 8 executions per daemon and 4 per source: each running execution holds one blocking thread and one engine connection, and DuckDB runs a query on several threads.
  A per-source limit above the per-daemon limit is allowed and never reached, and a limit above Tokio's `Semaphore::MAX_PERMITS` is capped at it.
- The per-source key is the `SourceConfig` name: a request takes one permit for each distinct name among its sources, so each file of a multi-file DuckDB session takes one.
  The key is computed in one function, `source_names`, so the milestone that adds the source registry can re-key the limits to registry identifiers without changing the admission.
- Each limit is a Tokio `Semaphore`, fair in the order executions start waiting on it (`tokio-1.54.2/src/sync/semaphore.rs`, lines 19 to 24).
  The order is not strictly that of `submit`: a permit freed between a `submit` and the first poll of its supervisor task can go to a later `submit` that finds it free.
  An execution takes the permit of each of its sources in sorted name order, then the permit of the daemon.
  Taking the source permits first means an execution waiting on a busy source holds no daemon slot, so it never keeps an execution on an idle source from starting; the one global order means two executions never each hold a permit the other waits for.
- `submit` takes every permit that is free at once, so the execution it returns is `Running` when nothing limits it and `Queued` only while it waits on a limit.
  A supervisor task on the host's runtime then awaits the rest with `Semaphore::acquire_owned`, and leaves the queue if the execution is cancelled while it waits.
  The permits are moved into the blocking closure and dropped when it returns, on every path, before the terminal state is published, so a caller that sees a terminal state can count on the slots being free.

### States are in memory

The states of this milestone live in memory only and end with the daemon process.
The milestones that add the workspace store and sessions add the persistence of executions and an `Interrupted` state for an execution the daemon stopped by exiting, neither of which exists yet.

### `noetaxisd`

`noetaxisd` answers `--help` and `--version` (`noetaxisd 0.1.0`) on stdout with exit status 0; run without arguments it prints the help and starts nothing, and an unknown flag is a usage error on stderr with exit status 2.
It has no commands, no listener and no signal handling yet; later milestones add them.

### Features, dependencies and the test command

`noetaxis-daemon` has no Cargo features of its own.
It enables the core's `sqlite`, `duckdb` and `postgres` features unconditionally, since the daemon runs queries on every engine, and not `graph-store`, which nothing in it uses.
Its dependencies are `noetaxis-core`, `tokio` and `clap`, through the workspace pins, and its dev-dependency is `tokio-postgres`, for the core's test support module that loads the PostgreSQL fixture.
`tokio` adds `rt-multi-thread`, `sync` and `macros` in the daemon's own manifest entry, `tokio = { workspace = true, features = [...] }`; the root `[workspace.dependencies]` line keeps `rt`, `net` and `time`, which the daemon gets as well.
So the core's own builds resolve Tokio with exactly the features they did before, and `cargo tree -p noetaxis-core --no-default-features --features postgres -e normal` lists no `tokio-macros`.
`macros` adds one crate to `Cargo.lock`, `tokio-macros` 2.7.2, whose `syn` 3.0.10 the lock already held for `thiserror-impl`, `serde_derive` and `clap_derive`.

The test command of the crate is exactly:

```sh
cargo test -p noetaxis-daemon
```

Its PostgreSQL tests follow the repository's fixture rule: with `NOETAXIS_TEST_POSTGRES_URL` unset they return after a notice naming the variable, and with `CI` non-empty they fail instead.
With the fixture server, the command is:

```sh
bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon
```

### `rust-version`

The workspace `rust-version` stays 1.89.
The published `rust-version` of each crate the daemon adds or uses for the first time, read from `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/<crate>/Cargo.toml` on 2026-12-17, is 1.85 for `tokio` 1.54.2, 1.71 for `tokio-macros` 2.7.2 and 1.85 for `clap` 4.6.10, all below 1.89, so the rule of ADR 0002 raises nothing.

### CI

The daemon adds no CI job and no cargo step.
It is a member of the workspace, whose root manifest is virtual, so the existing `Lint` step of the `rust` job, `cargo clippy --all-targets -- -D warnings`, lints it, and the existing `Test` step, `cargo test --workspace`, runs its tests.
That `Test` step already has the PostgreSQL service, both fixture variables and the job's `CARGO_BUILD_TARGET`, and `CI` is set on the runner, so the daemon's PostgreSQL tests run against the service and fail rather than skip if the variables go missing.

Both steps resolve the workspace as one unit, with the features of the CLI and the daemon unified, so each builds one `libduckdb-sys` unit, as before, and with `CARGO_BUILD_TARGET` set the `Test` step reuses the DuckDB C++ build of the `Lint` step ([ADR 0007](0007-embedded-duckdb.md), "Build time").
The daemon enables the same `duckdb` features as the CLI, so its own build resolves the same unit as well: locally, `cargo build -p noetaxis-daemon -v` right after `cargo build -p noetaxis-cli` reports `Fresh libduckdb-sys v1.20001.0`.
The core-only steps of the `rust` job and the `rust-duckdb-only` job do not build the daemon and are unchanged.

The expected timing effect is small against the DuckDB compile that dominates the job.
Both workspace steps now also compile `tokio-macros`, Tokio once more with the daemon's three features in the unified set, and the daemon's library, binary and test targets; the `Test` step also links and runs them.
Locally, on a 10-core Apple M5, the daemon's SQLite and DuckDB execution tests finish in 0.31 s and its PostgreSQL tests against the fixture in 0.40 s of test time; no test sleeps to prove a state, and the longest deliberate wait in them is the 300 ms a cancel test gives a statement to reach the engine.
The runner's numbers for the `Lint` and `Test` steps with the daemon are not measured yet; they are deferred to the first CI run of this change, and the job keeps its 30-minute timeout until then.

Note of 2026-12-17, for the cross-device milestone of Phase 4: it adds the daemon's `tests/cross_device.rs` and the CLI's `tests/daemon_slice.rs` ([docs/cross-device-tests.md](../cross-device-tests.md)), which the existing `Test` step runs through `cargo test --workspace`, so again no job, no step and no DuckDB compile is added.
The vertical slice needs the step's PostgreSQL service and the sibling `noetaxisd` the same step builds, and fails rather than skips under `CI` without either.
Measured locally on the 10-core Apple M5 at commit f771962 on 2026-12-17, each command once, with the test executables already built by `cargo test --workspace --no-run` and the PostgreSQL fixture running.
The machine was not idle, with a load average between about 25 and 50, so these wall-clock times are upper bounds:

| Command | Wall clock |
| --- | --- |
| `cargo test -p noetaxis-daemon --test cross_device` | 4 s |
| `bash scripts/postgres-fixture.sh run cargo test --workspace --test daemon_slice` | 5 s |
| `bash scripts/postgres-fixture.sh run cargo test --workspace --test daemon_client --test daemon_source --test daemon_query --test daemon_remote --test daemon_slice` | 6 s |

The two whole commands were measured on the same 10-core Apple M5 at commit f0e96e2 on 2026-12-18, each once, with the test executables already built (cargo reported them fresh in under 0.3 s) and the PostgreSQL fixture running.
The wall clock is the time between the creation and the last write of each run's output file, and every test executable of both runs passed.
The machine's load during these runs was not recorded:

| Command | Wall clock |
| --- | --- |
| `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon` | 20 s |
| `bash scripts/postgres-fixture.sh run cargo test --workspace` | 105 s |

Both include the cross-device tests; the workspace command also includes the vertical slice.
The plan of the milestone measured the same commands at about 60 s and 226 s at the base commit 01473a8, before the cross-device tests.
The milestone only adds tests, so the difference most likely comes from the machine's load rather than from a faster suite; the estimate below uses the figures measured with the M7 tests.

Estimate of the CI `rust` job, not a measurement, which the first CI run of this change replaces.
The last measured run, on pull request #33 at commit f56b433 and before the daemon existed, took 16 min 34 s: the `Lint` step 11 min 43 s, the `Test` step 2 min 58 s and the other steps 1 min 53 s.
The daemon, the protocol crate and their tests, the cross-device ones included, add to it, on the assumptions below:

- to the `Lint` step, checking the Rust crates of the daemon and the protocol crate and their new dependencies, up to 2 minutes, since DuckDB's C++ compile, which dominates the step, is unchanged;
- to the `Test` step, compiling and linking the daemon, the protocol crate and their about 35 test executables, 3 to 5 minutes;
- to the `Test` step, running the daemon's tests and the CLI's `daemon_*` files, about 26 s locally (the daemon's 20 s from the table, `cross_device.rs` included, and the CLI's 6 s from the table above it), assumed 2 to 4 times as long on the runner, so 1 to 2 minutes.

That puts the job at about 21 to 26 minutes, under its 30-minute timeout with a margin of at least 4 minutes; the runner itself has varied by more than 3 minutes between runs of the same `Lint` step ([ADR 0007](0007-embedded-duckdb.md), "Build time").
The timeout stays 30 minutes until the first run measures the job.

## Trade-offs

A blocking-pool thread per running execution is simple and keeps every engine on the synchronous API it has, at the cost of one thread per running query; the per-daemon limit, 8 by default, keeps that far below the pool's 512 threads.
The PostgreSQL connector adds its own worker thread per connection behind that, as ADR 0009 records, so a running PostgreSQL execution holds two threads.
The bounded hand-off costs a channel hop per batch and lets an engine stall while its caller does not read, which is the point of the bound.
Repeating the interrupt every 10 ms costs a few calls on a blocking thread after a cancel, in exchange for never losing a cancel to the window before the statement starts.
Taking the source permits before the daemon permit lets an execution on a busy source hold that source's slot while it waits for the daemon, which only delays executions on the same source.
Enabling three engine features unconditionally makes the daemon compile DuckDB and the PostgreSQL TLS stack in every build, which a daemon that runs every engine needs anyway.
Putting the minimal client in `noetaxis` gives users one command, at the cost that a machine that only attaches to a remote daemon still builds the engines.

## Limitations

- Executions, their states and the limits live in memory; nothing survives a restart, and no `Interrupted` state exists yet.
- The per-source key is the source's name, not its identity: two different sources with the same name share one per-source limit until the source registry gives them identifiers.
- A running execution stops only as fast as its engine honors an interrupt; a connector call that ignores it keeps its blocking thread and its slots until it returns, and Tokio's runtime shutdown waits for a started `spawn_blocking` closure (`tokio-1.54.2/src/task/blocking.rs`, lines 112 to 116).
- Routing errors are found inside the blocking closure, after admission, so a request no engine can run takes its slots briefly before it fails.
- `noetaxisd` runs nothing yet: it has no command, listener, signal handling, protocol, session or authentication, and the execution host is reached only as a library.
- The CI timing of the daemon's build and tests on the runner is not measured; see "CI".

## Reversibility

The daemon crate is new and nothing depends on it, so removing it is deleting `crates/noetaxis-daemon`, its member line in the root manifest, and its `tokio-macros` entry in `Cargo.lock`; the core and the CLI do not change.
The execution module's public API is used only by its tests, so the process model can change freely until a later milestone builds on it.
Re-keying the per-source limit is a change of `source_names`.
Moving the minimal client into a binary of its own later is moving its subcommands; the decision costs nothing until that milestone, since no client code exists.
`noetaxis-protocol` does not exist yet, so its decision can be revised by the milestone that would create it.

## Evidence

- Tests, all in `cargo test -p noetaxis-daemon`, the PostgreSQL ones against the fixture server (`bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon`), each from inside a multi-thread Tokio runtime (`#[tokio::test(flavor = "multi_thread")]`) and through `ExecutionHost` and the router, never a connector directly:
  - `crates/noetaxis-daemon/tests/execution.rs`: `sqlite_runs_a_query_to_completion`, `duckdb_runs_a_query_to_completion`, `duckdb_runs_a_query_over_several_files_to_completion`, `sqlite_streams_a_result_in_several_batches`, `duckdb_streams_a_result_in_several_batches`, `sqlite_cancels_a_query_between_batches`, `duckdb_cancels_a_query_between_batches`, `sqlite_cancels_a_query_running_in_the_engine`, `duckdb_cancels_a_query_running_in_the_engine`, `the_daemon_limit_queues_an_execution_until_a_slot_frees`, `the_source_limit_queues_only_executions_on_the_busy_source`, `cancelling_a_queued_execution_never_opens_its_source`, `sqlite_refuses_a_write_and_releases_its_slots`, `duckdb_refuses_a_write_and_releases_its_slots`, `a_routing_error_surfaces_unchanged`, `dropping_an_undrained_execution_frees_its_slot`, `the_default_limits_are_the_documented_ones` and `a_failed_connection_never_shows_the_credential`;
  - `crates/noetaxis-daemon/tests/postgres.rs`: `postgres_runs_a_query_to_completion`, `postgres_streams_a_result_in_several_batches`, `postgres_cancels_a_running_query`, `postgres_cancels_a_query_between_batches` and `postgres_failed_executions_never_show_the_password`;
  - `crates/noetaxis-daemon/tests/noetaxisd.rs`, which spawns the built `noetaxisd`: `help_prints_usage_naming_noetaxisd_on_stdout`, `version_prints_name_and_workspace_version_on_stdout`, `bare_run_prints_help_on_stdout_and_succeeds` and `unknown_flag_is_a_usage_error_on_stderr`;
  - the doc test of `Limits` in `crates/noetaxis-daemon/src/execution.rs`, a `compile_fail` example of `Limits::new(0, 1)`.
- The cancel and limit tests read the queued, running and terminal states from the execution, never from elapsed time, and the cancel tests then run another query on the same host with one slot, which shows the slot was freed.
- Without the URL: `env -u NOETAXIS_TEST_POSTGRES_URL CI=1 cargo test -p noetaxis-daemon --test postgres` fails, naming `NOETAXIS_TEST_POSTGRES_URL`, and without `CI` it passes after the notice.
- Feature isolation: `git diff` of `crates/noetaxis-core/Cargo.toml` against the base of this milestone is empty, `cargo tree -p noetaxis-core --no-default-features -e normal` lists no `tokio`, `mio`, `hyper`, `axum` or `socket2`, and the crates of `cargo tree -p noetaxis-core --no-default-features --features postgres -e normal` are the same as on `main`.
- DuckDB build unit: `cargo build -p noetaxis-daemon -v` after `cargo build -p noetaxis-cli` reports `Fresh libduckdb-sys v1.20001.0`, run on 2026-12-17.
- Crate sources, relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` and read on 2026-12-17: every `tokio-1.54.2` path cited above, and the `rust-version` and `license` fields of `tokio-1.54.2/Cargo.toml`, `tokio-macros-2.7.2/Cargo.toml` and `clap-4.6.10/Cargo.toml`.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 12: the crates of this milestone and the Tokio capabilities verified for it.
