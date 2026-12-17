# ADR 0020: Event stream, snapshot, replay, idempotency and retention

Status: Accepted (2026-12-17), amended by [ADR 0024](0024-execution-states-recovery-and-shutdown.md) for the one transaction that completes a query; see its [completing transaction](0024-execution-states-recovery-and-shutdown.md#the-completing-transaction-an-amendment-to-adrs-0018-and-0020)

## Context

[ADR 0018](0018-identity-format-and-event-sequence.md) gave every workspace its own event sequence: each committed transition records exactly one event, in the same transaction, with the next number of the workspace, and it deferred replay until there was a snapshot, a cursor and a retention policy.
[ADR 0019](0019-local-transport-and-local-authentication.md) put the session protocol on an authenticated loopback listener, with HTTP requests and a WebSocket per followed workspace.

A client now has to start from a consistent state, follow every later change live without a gap or a duplicate, survive a dropped connection or a daemon restart by resuming from where it was, and retry a mutation whose response it lost without making the change twice.
The daemon has to do this without holding every event forever, without letting a client that stops reading hold back the daemon or other clients, and without sending an event that a failed transaction never committed.
Events can also be committed outside the daemon process: the administrative commands of `noetaxisd` write to the same store beside a running daemon ([ADR 0017](0017-workspace-store-and-state-directory.md)).

The wire format is specified with examples in [docs/protocol/v1.md](../protocol/v1.md); this record states why the stream, the snapshot, replay, idempotency and retention work as they do.
The code is `crates/noetaxis-daemon/src/service/stream.rs`, `src/transport/ws.rs`, the keyed writes, `Store::snapshot` and `Store::events_after` of `src/store.rs`, and migration step 2 of `src/store/migrations.rs`.

## Alternatives

### Stream scope

- **One stream of every workspace's events.**
  It would need a global order that ADR 0018 rejected, and a client following one workspace would filter out everything else.
  Rejected.
- **One stream per workspace, ordered by the workspace's sequence.**
  The cursor is the workspace's `seq`, so replay is one range read and the stream's order is the commit order of the workspace.
  This is the chosen option, confirming ADR 0018.

### Getting committed events to the streams

- **Push the event payloads from the code that committed them, through a broadcast channel.**
  A subscriber would join the channel and also read the store for its replay, and the switch from one to the other is where a gap or a duplicate hides: an event committed between the replay read and joining the channel is lost, one committed after joining but before the read ends is sent twice, unless both are deduplicated by `seq`.
  Events committed by another process never pass through the channel.
  A lagging receiver of Tokio's `broadcast` drops messages silently.
  Rejected.
- **Pull from the store: the committer only signals that a workspace advanced, and each subscription reads its events from the store after its own cursor.**
  There is one read path for replay and live events, so the boundary between them is just the next read after the cursor.
  Every event sent was read from the committed store.
  A periodic read finds events of other processes too.
  This is the chosen option.

### Events committed outside the daemon

- **Ignore them until the daemon's next own commit to the workspace.**
  A client would wait for an unrelated change to see a change an operator made.
  Rejected.
- **Watch the database files for changes.**
  It would add a file notification crate and its platform differences for a signal a store read gives as well.
  Rejected.
- **Read the store periodically while a subscription is idle.**
  It costs one small read transaction per idle subscription per period and bounds the delay.
  This is the chosen option.

### Retention

- **Keep every event.**
  The store and replay would grow without a bound.
  Rejected as the default; the store still allows it, and the administrative commands open it that way.
- **Delete events older than a duration.**
  How far a client can fall behind would depend on how busy the workspace was.
  Rejected.
- **Keep the last N events of each workspace, deleted in the transaction that records a new one.**
  The bound on storage and on replay is a count, independent of time and of other workspaces, and no background job is needed.
  This is the chosen option.

### Slow clients

- **An unbounded queue per client.**
  A client that stops reading would grow the daemon's memory without a bound.
  Rejected.
- **Wait for the slowest client.**
  One stuck client would stall every other client of the workspace.
  Rejected.
- **Drop events for a slow client and keep the stream open.**
  It would be a silent gap.
  Rejected.
- **A bounded queue per subscription, and disconnecting a live client whose queue is full, with a reason.**
  The client knows it was cut off and resumes from its cursor by replay.
  This is the chosen option.

### Idempotency keys

- **Keep keys in memory.**
  A retry after a daemon restart would make the change again.
  Rejected.
- **Keep keys in the store, written in the same transaction as the change and its event.**
  A key exists exactly when its change committed.
  This is the chosen option.
- **Fingerprint a request with a hash.**
  It would add a hash crate for a comparison the request's canonical text does as well, at the size of a small request.
  Rejected; the fingerprint is the canonical JSON text itself.

## Choice

### Stream scope and wire schema

A client follows one workspace at `GET /v1/workspaces/{workspace_id}/events` with a WebSocket upgrade, with the local token of ADR 0019 on the upgrade request; without it, the request is answered 401 with `unauthenticated` and never upgraded.
Each message is one JSON object in a text frame, tagged by `type` (`ClientMessage` and `ServerMessage` in `crates/noetaxis-protocol/src/event.rs`):

1. The client sends `subscribe` with the versions it speaks and its cursor `after`, the `seq` of the last event it applied, 0 for none.
   It must arrive within 30 seconds of the upgrade (`transport::ws::SUBSCRIBE_TIMEOUT`).
2. The daemon negotiates the version as over HTTP and answers `subscribed` with the version, the cursor and `latest_seq`, the workspace's latest sequence number when it accepted the subscription; or `resnapshot_required`; or `error` with `unsupported_version`, `unknown_workspace` or `invalid_request`.
3. Each event follows as an `event` message, in increasing `seq`, each once.
4. The daemon ends a stream with a WebSocket close whose code and reason are a `DisconnectReason`: 4000 `slow_consumer`, 4001 `resnapshot_required`, 4002 `unsupported_version`, 4003 `unknown_workspace`, 4004 `invalid_request`, 1011 `internal`, after the `error` or `resnapshot_required` message that explains it, if any.

A reader skips message types and event types it does not know, as the protocol's compatibility rules require.

### Snapshot

`GET /v1/workspaces/{workspace_id}/snapshot`, and the answer to attach, is the workspace with its sessions and blocks read in one store read transaction (`Store::snapshot`).
Its `seq` is the workspace's `last_seq` in that transaction, so the snapshot holds the effect of every event up to `seq` and of none after.
A client applies the snapshot and subscribes with `after` set to its `seq`; the snapshot plus the events it then receives is the workspace's state, however many writers commit meanwhile.

### Replay and live events

`Service::subscribe` starts watching the workspace's advanced signal, then reads the retained range of the workspace in one read transaction (`Store::events_after` with a limit of 0), and decides before anything is sent:

- a cursor older than the retained events or beyond the latest sequence number gets `resnapshot_required`;
- any other cursor gets a `Subscription`, whose `latest_seq` is the latest sequence number of that read.

Each subscription has a feeder task.
It marks the advanced signal seen, reads up to a page of events after its cursor with `Store::events_after` on a blocking thread, queues them in order and moves its cursor to each one queued.
It reads again at once after a page with events, and after an empty one waits for the advanced signal, the periodic check or the end of the subscription.
Because the signal is marked seen before the read, a commit signalled during the read wakes the next wait, and because the next read starts after the cursor, no event is skipped or read twice.
The feeder also checks that each event's `seq` is one more than its cursor, and ends the subscription with an internal error otherwise, so a gap can never be sent.

The advanced signal is a `tokio::sync::watch` per workspace holding the highest `seq` this process committed; the service raises it after every keyed write that committed an event, and `noetaxisd run` raises it after each committed control line.
It carries no event, so nothing reaches a stream except what a feeder read from the committed store, and a write that fails before its commit, which raises nothing and leaves nothing in the store, sends nothing.

### Events committed outside the daemon

An administrative command, such as `noetaxisd session create` beside a running daemon, commits in its own process, which raises no signal in the daemon.
Every idle feeder reads the store every 250 ms (`service::EXTERNAL_COMMIT_CHECK`), so such an event reaches every live stream of its workspace within about that delay, in its place in the sequence, and replay includes it like any other event.

### Retention

`noetaxisd run --event-retention <N>`, else the `NOETAXIS_EVENT_RETENTION` environment variable, else 100000 (`service::DEFAULT_EVENT_RETENTION`), sets how many of the latest events of each workspace the daemon's store keeps; N is a positive integer, and any other value stops `run` with an error before it starts.
Each write of the daemon deletes, in its own transaction, the events of its workspace whose `seq` is at most the workspace's latest minus N, so a workspace keeps its events until its next write.
The administrative commands open the store without a count and delete nothing.
The `minted_ids` rows of deleted events stay, so their IDs are never minted again (ADR 0018).

### The resnapshot answer

A cursor `after` can be followed when `first_available_seq - 1 <= after <= latest_seq`, where `first_available_seq` is the oldest retained `seq`.
Any other cursor gets the `resnapshot_required` message, with `first_available_seq` and `latest_seq`, and the close 4001, before any event: never a silent gap.
The same answer as an error body carries the code `resnapshot_required`, HTTP status 410, for a client that reports it.
A subscribed client that reads its replay so slowly that retention deletes events its feeder has not read yet gets the same message and close at that point, after the events it already received.

### Idempotency

Every mutating request carries an `Idempotency-Key` header of 1 to 128 printable ASCII characters; without one it is refused with `missing_idempotency_key` and changes nothing.

- **Scope.** A key belongs to the store: one key names one change across all connections, all workspaces and every restart of the daemon on the same state directory.
- **Fingerprint.** The request's fingerprint is the canonical JSON text, object keys sorted and no whitespace, of the operation's name and its parameters: the path IDs and the body as version 1 parsed it, so field order, whitespace and unknown fields do not matter.
- **First use.** The keyed write looks the key up in its `BEGIN IMMEDIATE` transaction and, for an unknown key, makes the change, records its event and inserts the key row with the fingerprint and the serialized response, all in that one transaction (migration step 2, table `idempotency_keys`).
- **Retry.** The same key with the same fingerprint is answered with the stored response text, unchanged, and records nothing.
  Two requests with the same key at once are serialized by the store's single writer, so the second sees the first's key.
- **Reused key.** The same key with a different fingerprint is refused with `idempotency_key_reused`, HTTP status 409, and changes nothing; the first request with that key still gets its first response.
- **Failures.** A refused or failed request stores no key, so a retry is evaluated again.
  A request that changes nothing, such as a rename to the current name, stores its key at the workspace's latest `seq` without an event, so a retry returns the same response and does not rename later.
- **Expiry.** A key row records its workspace and sequence position, and retention deletes it with the events of its workspace up to that position, so a key lives exactly as long as the event its change recorded.
  A request with an expired key is a new request.

### Slow clients

Each subscription queues at most the event buffer: `noetaxisd run --event-buffer <N>`, else the `NOETAXIS_EVENT_BUFFER` environment variable, else 1024 events (`service::EVENT_BUFFER`).
Each WebSocket connection runs in its own task with its own subscription and queue, so a slow connection holds back no other stream and no HTTP request.

- Until the client has taken its backlog, the feeder waits for room in the queue, so a client can replay any retained range at its own pace.
  The backlog is every event the feeder queued before it caught up with the store, that is before a read returned no event or reached the workspace's latest `seq` of that read; it includes the events committed while the client replays, not only those up to `latest_seq`.
  The backlog is taken first, so it is gone once the queue holds no more events than the feeder queued since it caught up.
- After that the client is live: an event that finds the queue full, which then holds only events committed after the backlog, ends the subscription with `slow_consumer` instead of waiting.
  So a client that reads steadily through a backlog longer than the buffer while writers commit is never cut at the boundary between replay and live events.
- The connection's writer waits for the socket to take each event frame and watches for the end at the same time, so a client that stopped reading is cut off even while a frame is pending.
  A frame the socket already took goes out before the close, so the client receives a prefix of the stream in order and then the close 4000 `slow_consumer`.
- Writing the close and reading the client's reply is bounded by 30 seconds (`transport::ws::WRITE_TIMEOUT`); a client that takes neither loses the connection without the close.

The client reconnects and subscribes from the last event it applied, and replay brings it up to date with no gap and no duplicate.

## Trade-offs

Pulling from the store costs one read transaction per page per subscription where a broadcast would share one payload, and an idle subscription reads the store four times a second; in exchange, replay and live events cannot disagree, an event is never sent before its commit, and commits of other processes arrive without a second mechanism.
The periodic check bounds the delay of an administrative commit at about 250 ms rather than delivering it at once.
Keeping only the last N events means a client that was away longer than N changes must take a new snapshot, and a key retried after its event was deleted makes the change again.
Disconnecting a slow live client costs it a reconnect and a replay, in exchange for a hard bound on the daemon's memory per client and for never stalling other clients.
Storing the canonical request text as the fingerprint costs its size per key, which is small for the requests of version 1.

## Limitations

- An event committed by another process reaches live streams only at the next periodic check of each subscription, up to about 250 ms later.
- Retention is applied by the daemon's writes only: a workspace written only by administrative commands keeps every event until the daemon next writes to it.
- The event buffer is a count of events, not of bytes; a workspace with very large events holds up to that many of them per subscription.
- A client that falls more than the event buffer behind while live is disconnected even if it would have caught up; the buffer setting is the knob.
- A client that stops reading before it has taken its backlog is not disconnected: its feeder keeps waiting for room, holding only its own task and its bounded queue.
- Idempotency keys expire with the events of their workspace, not after a duration; a workspace that is never written again keeps its keys.
- The stream carries no heartbeat; a client detects a dead daemon by its connection ending.

## Reversibility

The wire messages and close codes are the protocol's, versioned with it; the delivery behind them is internal to the daemon.
Replacing the periodic check with a change signal from the store, such as `PRAGMA data_version`, is a change of the feeder's wait in `src/service/stream.rs`.
The retention count and the event buffer are settings, and their defaults can change at any release.
Moving idempotency keys to a hash fingerprint or a time-based expiry is a new migration step on `idempotency_keys`.

## Evidence

Tests of this decision against a real `noetaxisd` process over real sockets, each with its own state directory under `CARGO_TARGET_TMPDIR`, its own ephemeral port and readiness instead of sleeps, in `crates/noetaxis-daemon/tests/events.rs` with the harness `tests/daemon_support/mod.rs`:

- `event_stream_upgrades_without_a_valid_local_token_are_refused_before_upgrading`: an upgrade without a token, with a wrong one or without a scheme is answered 401 with `unauthenticated`, one with the token is upgraded, and the path answers a plain request with `invalid_request`.
- `a_refused_subscription_gets_a_structured_answer_and_the_matching_close`: unsupported versions, unknown and malformed workspace IDs, and first messages that are not a subscription.
- `a_cursor_yields_exactly_the_later_events_in_order_and_the_latest_cursor_only_live_ones`: replay from cursors 0, 3 and 6 matches the store's events, and the latest cursor yields only live events.
- `snapshot_then_follow_under_concurrent_writers_receives_every_later_event_once_in_order`: four writer connections commit while a client takes a snapshot and follows from its `seq`; it receives every later `seq` once and in order, and the snapshot plus the events equals the final snapshot.
- `a_cursor_older_than_retention_is_told_to_resnapshot_and_then_follows_from_a_snapshot`: with `--event-retention 3`, older cursors and cursors beyond the latest get `resnapshot_required` and the close 4001, the oldest followable cursor replays, and a client that takes a snapshot follows from it.
- `a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up`: with `NOETAXIS_EVENT_BUFFER=8` and 64 KiB names, a client that stops reading is closed with 4000 `slow_consumer` after an in-order prefix, a second client receives every event in order, every request is answered, and the first client catches up by replay with no gap or duplicate.
- `a_reading_client_replaying_more_than_the_buffer_under_a_writer_reaches_live_events`: with `NOETAXIS_EVENT_BUFFER=8`, a backlog of 48 renames with 64 KiB names and a writer committing throughout, a client that reads steadily replays the backlog, receives 200 events past its `latest_seq` and then every commit up to the last, in order and without a close.
- `every_streamed_event_is_already_stored_and_commits_from_beside_the_daemon_reach_the_stream`: every received event is already in `noetaxisd workspace show`, refused mutations, an unchanged rename and attach and detach send nothing and the next `seq` is contiguous, and an event committed by `noetaxisd session create` beside the daemon reaches the live stream in order.
- `run_refuses_event_settings_that_are_not_positive_integers_before_it_starts`: the flags and environment variables of retention and the event buffer, and that the flag wins.
- `a_write_that_fails_before_its_commit_sends_no_event_to_a_subscription`: in process, a write failed through `Store::set_before_commit` sends nothing to a subscription, whose next event is the next committed one.

Unit tests: `service::stream::tests::the_documented_defaults_hold` and `service::stream::tests::each_end_closes_the_stream_with_its_reason`.

Idempotency and snapshots over the protocol, in `crates/noetaxis-daemon/tests/protocol.rs`: `a_key_retried_on_the_same_connection_answers_the_first_response_and_changes_once`, `a_key_retried_on_a_new_connection_answers_the_first_response_and_changes_once`, `a_key_retried_after_the_daemon_restarts_answers_the_first_response_and_changes_once`, `a_mutating_request_without_a_valid_idempotency_key_is_refused_and_changes_nothing`, `a_key_reused_for_another_request_is_refused_and_changes_nothing`, `a_snapshot_answers_the_state_with_the_sequence_number_it_reflects` and `attach_and_detach_leave_every_session_and_event_unchanged_even_when_a_connection_drops`.

The store's part, in `crates/noetaxis-daemon/tests/store.rs`: `a_keyed_write_sent_twice_commits_once_and_returns_the_same_response`, `a_key_reused_with_another_request_is_refused_and_changes_nothing`, `a_keyed_rename_to_the_same_name_stores_its_key_and_records_no_event`, `a_failed_keyed_write_stores_no_key`, `a_keyed_write_failed_before_its_commit_rolls_back_its_key_with_its_event`, `a_snapshot_is_the_state_at_its_sequence_number_while_a_writer_commits`, `events_after_a_cursor_are_exactly_the_later_ones_in_order` and `retention_keeps_the_last_events_and_answers_an_older_cursor_as_too_old`; in `tests/store_migrations.rs`, `the_store_is_at_version_2_with_idempotency_keys_added_by_step_2` and `a_version_1_store_with_data_is_migrated_to_version_2_with_its_data_intact`.
All of these pass under `cargo test -p noetaxis-daemon`.

This decision adds no crate.
The capabilities it relies on, read in their source under `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`:

- Tokio's bounded `mpsc::Sender::try_send` fails with `TrySendError::Full` instead of waiting when the channel has no capacity (`tokio-1.54.2/src/sync/mpsc/bounded.rs` line 924), `send` waits for capacity (line 816), and `closed` completes when the receiver is dropped (line 862); `Receiver::recv` is cancel safe (line 199), so it can be a branch of `select!`.
- `watch::Receiver::borrow_and_update` marks the value seen (`tokio-1.54.2/src/sync/watch.rs` line 676), and `changed` completes for any later change and fails only when the sender is gone (line 836).
- `time::interval` (`tokio-1.54.2/src/time/interval.rs` line 73) with `MissedTickBehavior::Delay` (line 283, set at line 629) paces the periodic check without bursts after a busy period.
- axum's `WebSocket::send` and `recv` (`axum-0.8.9/src/extract/ws.rs` lines 560 and 555) are tokio-tungstenite's sink and stream, whose `start_send` keeps a message it accepted queued in the connection even when the write would block (`tokio-tungstenite-0.29.0/src/lib.rs` lines 345 to 363) and whose `poll_ready` and `poll_flush` flush that queue first (lines 333 and 365); so a send abandoned for the end of a subscription leaves its frame whole before the close.
  `WebSocketUpgrade::max_message_size` and `max_frame_size` (`axum-0.8.9/src/extract/ws.rs` lines 195 and 201) bound what a client can send.
- tungstenite's blocking client (`tungstenite-0.29.0/src/client.rs` line 175) and `WebSocket::read` (`src/protocol/mod.rs` line 259), which answers a close while reading (line 449), drive the test streams; Tokio's `TcpSocket::set_recv_buffer_size` (`tokio-1.54.2/src/net/tcp/socket.rs` line 389) gives the slow test client a small receive buffer.
