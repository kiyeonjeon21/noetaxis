# ADR 0024: Execution states, recovery and shutdown

Status: Accepted (2026-12-17); amends [ADR 0018](0018-identity-format-and-event-sequence.md) and [ADR 0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md); amended in the remote access milestone (2026-12-17) so an SQL block follows its most recent query and a query refused before its statement runs never shows `running`

## Context

The query milestone runs SQL blocks through `noetaxisd`: an execute request creates a query, a driver runs it on the execution host of [ADR 0016](0016-daemon-crate-boundary-and-process-model.md), and a completed result is kept as an artifact ([ADR 0023](0023-artifact-storage-and-portable-export.md)).
Until now the execution host's states lived in memory only, and the `queries` table of the store, with its `execution_state` column, was unused ([ADR 0017](0017-workspace-store-and-state-directory.md)).
A query's state now has to be durable, visible to every client through the event stream ([ADR 0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md)), and settled exactly once although several causes can race to end it: the engine finishing, a cancel request, an artifact cap, the daemon stopping.

[ADR 0018](0018-identity-format-and-event-sequence.md) and ADR 0020 state that each committed transition records exactly one event in the same transaction.
Completing a query changes three things at once: the query, a new artifact and a new `table` block that shows it.

`noetaxisd run` so far had no signal handling: SIGTERM and SIGINT ended it as SIGKILL does, which the store and its lock survive (ADR 0017).
A query that was running when the process ended would stay `running` in the store forever, and a client following the event stream would see its connection drop with no reason.

The first version of this record moved a query's `sql` block with every transition of any of its queries, and recorded `running` as soon as the execution host gave the query a slot.
Two defects followed from that, found after the query milestone and fixed in the remote access milestone.
When a block was executed twice and the older query ended after the newer one was queued, the older query's end overwrote the block's lifecycle: a block whose latest query was still queued showed `cancelled`.
And a query refused before anything ran, a write refused by the connector's read-only check or a source that does not open, showed `running` and a `query.running` event with a `started_at` for a statement that never reached the engine.
This record now states the corrected rules in place; the sections "The transition table", "One transaction per transition" and "How a query ends" carry them.

This record decides the transition table and how it is enforced, how a transition and its events are written, how the block's row limit, the caps, a timeout and a cancel end a query, what a starting daemon does with unfinished queries, and how the daemon stops on a signal.
The module documentation of `crates/noetaxis-daemon/src/store/queries.rs`, `src/service/queries.rs`, `src/service.rs` ("Shutting down") and `src/main.rs` is the specification; the wire form is "Execution states", "Queries and artifacts" and "Shutdown and restart" of [docs/protocol/v1.md](../protocol/v1.md).

## Alternatives

### Where the transition rule lives

- **In the driver only.**
  A cancel request and the driver run on different tasks; each would read the state and then write, and two of them could both write a terminal state.
  Rejected.
- **In the store, checked inside the write's own `BEGIN IMMEDIATE` transaction.**
  The write reads the current state and refuses an illegal move under the same lock that serializes every write, so the first terminal state wins and the other write changes nothing.
  This is the chosen option.

### Events of a completion

- **One transaction per state change: the query, then the artifact, then the `table` block.**
  A crash between them would leave a completed query without its artifact, or an artifact without the block that shows it.
  Rejected.
- **One transaction with one event, `query.completed`, carrying the artifact and block in its payload.**
  The artifact and the block would be created with no event of their own, so a client following `artifact.*` and `block.*` events would miss them.
  Rejected.
- **One transaction with three state changes and one event for each, with consecutive sequence numbers.**
  This is the chosen option.

### What the block's row limit means

- **Complete with `truncated` true, as the caps do.**
  A block's `max_rows` is the limit its author set for the query; reporting a cut-off result as completed would let a client take it for the full answer.
  Rejected.
- **Fail with `row_limit`, as the core's `Error::RowLimit` and the CLI's exit status 3 do.**
  This is the chosen option.

### A query left unfinished by a dead daemon

- **Run it again at startup.**
  The client that asked for it may be gone, the source may have changed, and a statement that killed the daemon would kill it again.
  Rejected; automatic re-run is a non-goal.
- **Record it `interrupted`, once, and never run it.**
  This is the chosen option.

### What an `sql` block's lifecycle follows

- **Every transition of every query of the block.**
  Simple, but the last query to change decides the block, so an older query that ends after a newer one was queued, by a cancel, a failure or a late completion, overwrites the newer query's state.
  Rejected; this was the first version of this record.
- **The block's most recently created query.**
  The block shows the state of the run its author asked for last, and a move of an older query changes the query and its event only.
  This is the chosen option.

### When `running` is recorded

- **When the execution host gives the query a slot.**
  The slot comes before the source opens and before the connector's read-only check, so a refused query showed `running`.
  Rejected; this was the first version of this record.
- **When the first result schema arrives.**
  A long statement that returns nothing for a while, such as PostgreSQL's `pg_sleep`, would stay `queued` while it runs, hidden from clients and from a cancel that waits for `running`.
  Rejected.
- **When the statement is handed to the engine, after the source opened and the connector's own check accepted it.**
  The check that every connector already ran first inside `execute` is also offered on its own (`Connection::check_statement`), so the host can run it before it marks the execution executing.
  This is the chosen option.

### Signal handling

- **The `signal-hook` crate directly, or `libc` handlers.**
  A handler of our own would need `unsafe`, which the daemon forbids.
  Rejected.
- **Tokio's `signal` feature, `tokio::signal::unix::signal`.**
  The handler is registered inside Tokio through `signal-hook-registry`, and the daemon awaits it as a stream on its runtime with safe code.
  This is the chosen option.

## Choice

### The transition table

A query is recorded `queued`, and then moves only as this table allows:

| From | Allowed next states |
| --- | --- |
| (new) | `queued` |
| `queued` | `running`, `failed`, `cancelled`, `interrupted` |
| `running` | `completed`, `failed`, `cancelled`, `interrupted` |
| `completed` | none |
| `failed` | none |
| `cancelled` | none |
| `interrupted` | none |

Every other pair, staying in a state included, is illegal.
A query moves from `queued` straight to a terminal state when it ends before its statement reached the engine: `failed` when it is refused first, `cancelled` or `interrupted` when it is stopped while it waits (see "How a query ends").
So a `running` query always had its statement handed to the engine, and a query that ended from `queued` has no `started_at`.
The same table is written in these places, and the two functions are each checked against it by a unit test:

- `ExecutionState::can_move_to` in `crates/noetaxis-daemon/src/store/records.rs`, which the store enforces;
- the table in the module documentation of `src/store/queries.rs`;
- `ExecutionState::can_transition_to` in `crates/noetaxis-protocol/src/message.rs`, with `is_terminal` for the four final states, and the table of "Execution states" in the protocol document.

An illegal write fails with `StoreError::IllegalTransition`, naming the query, the state found and the state asked for, and its transaction rolls back: the query, its block, the workspace's `last_seq` and the event log are unchanged.
Completing is reachable only through `Store::complete_query`, so a plain transition to `completed` is refused too.

### One transaction per transition

Each move is one `BEGIN IMMEDIATE` transaction that updates the query's state, times and error, and records one event of the query, `query.queued`, `query.running`, `query.failed`, `query.cancelled` or `query.interrupted`.

An `sql` block's lifecycle follows its most recent query: the block's latest query by `created_at` and then by insertion order, the order in which the store lists queries.
A move of that query, queueing a new one included, moves the block in the same transaction to the lifecycle state of the same name with its version advanced by one.
A move of an older query of the block leaves the block's lifecycle and version as they are.
So when an older query is cancelled, fails, completes or is interrupted after a newer one was queued, the block keeps the newer query's state, `queued` while the newer one waits behind the older one and `completed` once the newer one completed, never the older query's end.
The block's most recent query is read inside the same transaction, under the write lock, so a new execute and an older query's end cannot both decide the block.

The event's payload carries the block's ID, its lifecycle as `block_lifecycle` and its version as `block_version`, both as they are after the transaction, moved or not, the state the query left and the state it entered, and for `failed` the error code: IDs, states, counts and an error code only, never a statement, a result row, an error message or a credential.
The block's change has no event of its own: its lifecycle and version are in the query's event, which is how a client that follows events keeps an `sql` block as the snapshot shows it.

An execute request records `queued` as a keyed write and answers the query in that state.
The driver records `running` only when the execution host reports that the statement was handed to the engine: the execution left its queue, the source opened, and the connector's check (`Connection::check_statement`, the same check `execute` makes first, now offered on its own) accepted the statement.
The execution host marks the execution executing right before it calls `execute` (`Execution::executing` and `Execution::executed`); its own states, `Queued`, `Running` and the terminal ones, keep their meaning.
So a query that waited on a slot shows `queued` until its statement runs, and a query refused before that never shows `running`.

### The completing transaction, an amendment to ADRs 0018 and 0020

`Store::complete_query` is the one write with three state changes, each with its event, in one transaction and with consecutive sequence numbers:

1. the query becomes `completed` and keeps the IDs of its artifact and `table` block, also after the artifact is deleted (`query.completed`);
2. its artifact is recorded (`artifact.created`);
3. a `table` block that shows the artifact is created in the session of the `sql` block, in the lifecycle state `completed` (`block.created`).

It also checks the workspace's artifact quota inside the same transaction (ADR 0023).
ADR 0018's "every later committed state transition ... adds exactly one event" and ADR 0020's "each committed transition records exactly one event, in the same transaction" are read from now on as: every committed state change records exactly one event in the transaction that commits it, and a transaction records one event per state change it makes.
The completion is the only transaction that makes more than one; every other write of the store still makes one state change with one event.
The sequence numbers stay without a gap or a duplicate, and an event still reaches a stream only once it is committed, read from the store.
After a commit, the service raises the workspace's advanced signal with the sequence number of the last event the commit recorded.

### How a query ends

The driver knows why its execution stopped and asks the store for the matching transition:

| End | State | Error code | Artifact |
| --- | --- | --- | --- |
| The whole result read | `completed` | none | Kept, `truncated` false |
| An artifact cap reached | `completed` | none | Kept, `truncated` true (ADR 0023) |
| The workspace quota refused the result | `failed` | `quota_exceeded` | None, file removed |
| A write statement or several statements (`Error::ReadOnly`) | `failed` | `read_only` | None |
| More rows than the block's `max_rows` (`Error::RowLimit`) | `failed` | `row_limit` | None, partial file removed |
| Longer than the block's `statement_timeout_ms` (`Error::Timeout`) | `failed` | `statement_timeout` | None, partial file removed |
| A source that does not open, or whose credential cannot be read | `failed` | `source_unavailable` or `secret_unavailable` | None |
| Any other engine or query error | `failed` | `query_failed` | None, partial file removed |
| A failure of the artifact file | `failed` | `internal` | None, file removed |
| A cancel request | `cancelled` | none | None, partial file removed |
| The daemon shutting down | `interrupted` | none | None, partial file removed |

A query that ends before its statement reaches the engine goes from `queued` straight to its terminal state, with no `running` state, no `query.running` event and a null `started_at`, so its events are exactly `query.queued` and then its end:

- `failed` with `read_only` when the connector's check refuses a write or several statements: SQLite's prepared-statement check, DuckDB's parser check, and PostgreSQL's client-side check, which sends nothing to the server;
- `failed` with `source_unavailable` when the source does not open, such as an SQLite file removed after its registration, or with `secret_unavailable` when its credential cannot be read;
- `failed` with `query_failed` when the request cannot be routed, or when SQLite cannot prepare the statement or DuckDB cannot parse it;
- `cancelled` for a cancel, or `interrupted` for a shutdown, that stops the query while it waits for a slot or before its statement was handed to the engine.

A query that fails once its statement executes passes through `running`: `row_limit`, `statement_timeout`, `query_failed` for an engine error, and also `read_only` when PostgreSQL itself refuses a write during execution, such as a function that writes, which the client-side check accepts and the server's read-only transaction refuses with SQLSTATE 25006.

The block's row limit is a limit of the query and fails it; the caps are limits of what the daemon keeps and truncate the artifact.
So a result over the block's limit is never reported as a clean full result, and a statement timeout is never reported as a cancel.

### Cancel

`POST /v1/queries/{query_id}/cancel` commits `cancelled` first, as a keyed write with its `query.cancelled` event, and then sets the stop reason of the live execution to cancel and cancels it on its engine, which interrupts SQLite and DuckDB and sends PostgreSQL's cancel request.
A query in a terminal state is answered as it stands with no `seq`, records no event and changes nothing: cancel of a terminal query is a no-op, which is how a cancel that loses a race with the query's own end is answered.
A driver whose transition is refused because the query already ended stops, cancels its execution and removes any file it wrote, so a cancelled query keeps no artifact even when its completion was about to commit.
A later query on the same source runs as usual: the execution host frees the source's slots when the cancelled execution's blocking closure ends.

### Startup recovery

`noetaxisd run`, after it opened and migrated the store and before anything else of the run, calls `Store::interrupt_unfinished`: every query found `queued` or `running` is moved to `interrupted`, each in its own transaction with its one `query.interrupted` event, in the order the queries were queued.
No query runs in the new process yet, so every unfinished one was left by a daemon that was killed; none is ever run again, and a client that wants its result executes the block again, which creates a new query.
A query that reached a terminal state between the read and its transition is left as it is.
The daemon then sweeps the artifact directory (ADR 0023) and only then prints its readiness line, so a client never sees a query of a dead daemon as `running` or a file without its record.
A daemon started on a restored export does the same to the queries the export holds unfinished.

### Signals and the shutdown order

The daemon's manifest enables Tokio's `signal` feature.
`run` creates the SIGTERM and SIGINT streams (`tokio::signal::unix::signal`) inside the runtime's context before it binds the listener and prints the readiness line, so a signal sent after the readiness line always reaches the shutdown; once installed, a handler stays for the life of the process, so a second signal during the shutdown is taken and ignored.
A task of the runtime waits for the first of the two signals, logs `shutting down` with its name, and runs `Service::shut_down` once:

1. the service moves to `ShuttingDown`: every new mutating request, an execute included, is refused with 503 and `shutting_down`, the accept loop drops the listener so a new connection finds none, and every open HTTP connection is asked to close once its request is answered;
2. every live execution gets the stop reason shutdown and is cancelled; each driver, which also watches the service's phase at every wait on its execution, records its query `interrupted` at once, without waiting for the engine's thread, and a driver that had not submitted its execution yet records `interrupted` without submitting it; a query whose result was already read in full is still completed;
3. it waits up to `SHUTDOWN_WORK_DEADLINE` (10 s) until no admitted work, the drivers included, remains;
4. it moves to `GoingAway`: each event stream sends every event committed up to then, the `interrupted` ones included, and closes with the code 1001 and the reason `going_away`, never with a bare connection drop;
5. it waits up to `SHUTDOWN_STREAM_DEADLINE` (5 s) until every stream wrote its close.

The task then wakes `run`'s main thread through a `oneshot` channel, which it receives with `blocking_recv` on a thread that drives no runtime.
`run` removes the `listen-address` and `local-token` files, shuts the runtime down with `Runtime::shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT)` (5 s), so an engine call that ignores its interrupt cannot hold the exit back, releases the state directory's lock, logs `stopped` and exits with status 0.
A deadline that passes is logged as a warning and the exit status is still 0; a query whose `interrupted` transition did not commit in time stays `queued` or `running` in the store and is recorded `interrupted` by the next start, as after a kill.
The three deadlines add up to 20 seconds.

## Trade-offs

Checking the table in the store costs a read of the query in every transition's transaction, in exchange for races that settle themselves: whichever terminal write commits first wins, and the loser changes nothing.
Three events in one transaction keep a completion atomic and every created record announced, at the cost of reading "one event per transition" as "one event per state change".
Carrying the `sql` block's lifecycle in the query's events instead of a `block.state_changed` halves the events of a query, at the cost that a client tracking blocks has to read query events to see an `sql` block's lifecycle move.
Letting only the most recent query move the block costs one read of the block's latest query, through the workspace's index on `queries`, in every transition's transaction, and a client that wants to see an older query end reads that query, not the block.
Running the connector's check before the statement is marked executing runs it twice, once on its own and once inside `execute`, which keeps `execute` safe for every other caller; the check is a parse or a prepare, far cheaper than the statement.
Never re-running an interrupted query loses its work, in exchange for a restart that never surprises a source with a statement nobody waits for.
Recording `interrupted` without waiting for the engine's thread makes the shutdown fast and its record certain, while the engine call ends on its own after its interrupt, or is abandoned by the runtime's shutdown timeout.

## Limitations

- An interrupted query is never resumed or re-run; its client must execute the block again.
- The shutdown's deadlines are constants, not settings.
- A second signal during the shutdown does not hurry it.
- An engine call that ignores its interrupt keeps its blocking thread until the runtime's shutdown timeout abandons it; the process then exits with it still running.
- The control lines on stdin and the administrative commands are not part of the shutdown: an administrative command beside a stopping daemon works on the store as before.
- Windows signals are not handled; the daemon is Unix only.
- A host power loss during a transition is covered by SQLite's recovery only as far as ADR 0017 verified, which excludes power loss.
- Whether a refused query shows `running` depends on which side refuses it: a write the PostgreSQL server refuses during execution (SQLSTATE 25006), or a syntax error the PostgreSQL server finds, passes through `running`, while the same kind of refusal by a connector's own check does not.
- The block's most recent query is found through the workspace's index on `queries` (`workspace_id`, `created_at`); there is no index on `block_id`, so the read scans the queries of the block's workspace.
- A clock that steps back between two executes of one block orders the two queries by their `created_at`, not by when they were executed.

## Reversibility

The transition table is `ExecutionState::can_move_to`; a new state, such as a paused one, is a new migration step for the `CHECK` constraint of `queries.execution_state`, a new row of the table in the code, the module documentation, the protocol and this record, and a new event type, which readers of version 1 skip.
Re-running interrupted queries later would be a new operation on an interrupted query, creating a new query, so recorded states would stay as they are.
Moving the deadlines into settings of `run` changes `src/service.rs` and `src/main.rs` only.

## Evidence

Tests of this decision run under `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon`, each daemon test against a real `noetaxisd run` on its own state directory under `CARGO_TARGET_TMPDIR`, unless noted.
A test named with `::` is a unit test in its source file.

The transition table and its enforcement (AC-9):

- `illegal_query_transitions_are_rejected_and_change_nothing` (`tests/store.rs`): every illegal pair, `completed` to `running` and `cancelled` to `completed` among them, and every completion of a query that is not `running`, fail with `StoreError::IllegalTransition` naming both states, and leave the whole database, the ID ledger and the event log unchanged.
- `every_allowed_query_transition_is_accepted_with_one_event` (`tests/store.rs`).
- `store::records::tests::the_transition_table_allows_exactly_the_documented_moves`, and in the protocol crate `message::tests::only_the_transitions_of_the_table_are_allowed` and `message::tests::execution_states_round_trip_and_unknown_states_are_kept`.

One transaction per transition and the completing transaction (AC-2):

- `a_queued_query_copies_its_block_and_moves_the_block_with_one_event` and `a_completion_records_its_three_events_atomically_with_consecutive_numbers` (`tests/store.rs`).
- `keyed_block_query_and_cancel_writes_replay_their_first_response`, `a_keyed_sql_block_needs_an_open_session_and_a_source_of_its_workspace` and `a_query_needs_an_sql_block_whose_source_is_still_registered` (`tests/store.rs`).
- `the_events_of_a_query_on_the_stream_equal_their_replay_and_hold_no_rows` (`tests/queries.rs`): `query.queued`, `query.running`, `query.completed`, `artifact.created` and `block.created` with consecutive numbers, live on the WebSocket stream and in replay from a cursor, equal, with no result row in any payload.
- `a_query_waiting_on_the_per_source_limit_stays_queued_until_a_slot_frees` and `retried_keys_answer_the_first_response_and_start_nothing_twice` (`tests/queries.rs`).

The block follows its most recent query:

- `an_older_query_that_ends_after_a_newer_one_was_queued_never_moves_the_block` (`tests/store.rs`): an older running query that completes, fails, is cancelled or is interrupted while a newer one is queued, running or already ended leaves the block's lifecycle and version, the `block_lifecycle` and `block_version` of its event, and the snapshot at the newer query's state, and the events replay to the snapshot; the newer query then still moves the block.
- `every_allowed_query_transition_is_accepted_with_one_event`, `a_queued_query_copies_its_block_and_moves_the_block_with_one_event` and `a_completion_records_its_three_events_atomically_with_consecutive_numbers` (`tests/store.rs`), with `block_lifecycle` in every query event.
- `an_older_query_cancelled_behind_a_newer_one_leaves_the_block_to_the_newer_query` (`tests/queries.rs`): two executions of one block share the one slot its source has left, the older one, running, is cancelled while the newer one is queued, and the block shows `queued`, then `completed`, never `cancelled`, in the snapshot and in every event's `block_lifecycle`.

How a query ends (AC-5):

- `a_query_refused_before_its_statement_runs_goes_from_queued_to_failed_without_running` (`tests/queries.rs`): a write and several statements on SQLite and on a DuckDB-routed CSV source, and an SQLite source whose file was removed after its registration, each end `failed` with `read_only` or `source_unavailable`, a null `started_at` and exactly the events `query.queued` and `query.failed`.
- `the_marker_password_is_in_no_query_record_artifact_event_error_or_log` and `a_write_refused_by_the_client_check_never_runs_and_a_write_the_server_refuses_ran` (`tests/queries_postgres.rs`, under the fixture rule): `DELETE FROM shop.customers` ends `failed` with `read_only` after `query.queued` and `query.failed` only, while a write through a function, refused by the server with SQLSTATE 25006, shows `query.running` first.
- `a_statement_refused_before_it_runs_ends_without_executing`, `a_statement_that_fails_or_is_cancelled_while_it_runs_was_executing` and `a_queued_execution_cancelled_before_it_starts_never_executes` (`tests/execution.rs`, in process): the execution host's executing mark.
- `check_statement_refuses_what_execute_refuses_and_runs_nothing` in the core's `tests/sqlite_query.rs` and `tests/duckdb.rs`, and `check_statement_refuses_what_the_client_check_refuses_and_sends_nothing` in `tests/postgres_readonly.rs`.
- `write_statements_end_failed_read_only_and_change_neither_the_source_nor_the_artifacts`, `a_result_past_the_row_limit_ends_failed_with_row_limit_and_keeps_nothing` and `a_statement_past_its_timeout_ends_failed_with_statement_timeout_not_cancelled` (`tests/queries.rs`).
- `service::queries::tests::core_errors_map_to_the_codes_of_a_failed_query`, `service::queries::tests::a_cancel_ends_by_its_stop_reason_and_any_other_error_fails` and `service::queries::tests::the_options_of_a_query_are_its_block_limits`, and the protocol crate's `error::tests::query_and_artifact_codes_have_their_wire_names`.
- The caps and the quota: the tests named in ADR 0023, "Evidence".

Cancel (AC-4):

- `cancel_ends_a_running_sqlite_query_cancelled_and_a_later_query_completes` and `cancel_ends_a_running_duckdb_query_cancelled_and_a_later_query_completes` (`tests/queries.rs`), and `cancel_ends_a_running_pg_sleep_cancelled_and_a_later_query_completes` (`tests/queries_postgres.rs`, under the fixture rule), each observing `running` before the cancel and `cancelled` with its event and no artifact after it.
- `cancel_of_a_query_that_already_ended_changes_nothing` (`tests/queries.rs`).
- Through the client, `a_running_query_is_cancelled_and_shows_cancelled` in `crates/noetaxis-cli/tests/daemon_query.rs`.

Startup recovery (AC-7):

- `a_query_running_at_sigkill_is_interrupted_once_at_the_next_start_and_never_run_again` (`tests/recovery.rs`): one `query.interrupted` event in replay, no later `query.running` or `query.completed` event and no artifact for it, the earlier artifact read by pages with the same content, and only recorded files in the artifact directory.
- `sigkill_during_artifact_writes_never_leaves_a_record_without_a_complete_file` (`tests/recovery.rs`).
- `interrupting_unfinished_queries_touches_only_queued_and_running_ones` and `recovery_interrupts_two_unfinished_queries_of_one_block_and_leaves_it_to_the_newer` (`tests/store.rs`): with two unfinished queries of one block the older one's `query.interrupted` leaves the block `queued` and the newer one's ends it `interrupted`; an unfinished older query of a block whose newer query completed leaves the block `completed`.

Signals and shutdown (AC-8):

- `sigterm_interrupts_the_running_query_closes_the_stream_going_away_and_exits_0` and `sigint_interrupts_the_running_query_closes_the_stream_going_away_and_exits_0` (`tests/shutdown.rs`): exit status 0, the `query.interrupted` event and then a close frame with the code 1001 and the reason `going_away` on an attached WebSocket client, a request after the signal refused or finding no listener and creating nothing, the address and token files removed, and the query `interrupted` with one event as the administrative commands and a restarted daemon show.
- `a_second_signal_during_the_shutdown_keeps_the_exit_status_0` (`tests/shutdown.rs`).
- `a_shut_down_service_refuses_new_work_and_ends_its_streams_after_their_events` (`tests/shutdown.rs`, in process): `shutting_down` for new work, and a subscription that yields every queued event before it ends going away.

The test binaries `tests/queries.rs`, `tests/artifacts.rs`, `tests/recovery.rs`, `tests/shutdown.rs` and `tests/export.rs` take each scratch path from `tests/scratch_support/mod.rs` and listen on ports the operating system chose, and every wait is for a state the daemon reports, a message or an exit, never for a fixed time, so several runs of them can go at once.

Tokio's `signal` feature and the runtime calls relied on, read in the source of Tokio 1.54.2, are in [technology-evaluation.md](../architecture/technology-evaluation.md), "The query milestone: Arrow IPC artifacts and signals".
