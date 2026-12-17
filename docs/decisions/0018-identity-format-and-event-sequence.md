# ADR 0018: Identity format and event sequence

Status: Accepted (2026-12-17), amended by [ADR 0024](0024-execution-states-recovery-and-shutdown.md) for the one transaction that completes a query; see its [completing transaction](0024-execution-states-recovery-and-shutdown.md#the-completing-transaction-an-amendment-to-adrs-0018-and-0020)

## Context

[ADR 0006](0006-workspace-session-block-identity.md) decided that the daemon mints the identity of every workspace, session, block, query and artifact, that IDs are opaque and never reused, and that a session ends only by an explicit close.
It left seven items open for Phase 4, in its section "Left open for Phase 4".
The workspace store of [ADR 0017](0017-workspace-store-and-state-directory.md) is the first code that mints and keeps these IDs and records the events of their state transitions, so the ID format, the event sequence and session close have to be fixed now.

The code is `crates/noetaxis-daemon/src/id.rs`, whose module documentation is the specification of the format, and the store in `src/store.rs` and `src/store/migrations.rs`, which mints IDs into its ledger and numbers events.
This record states the decisions behind it and settles or defers each of ADR 0006's seven open items.
The milestone names used for deferrals are the Phase 4 items of [master-prompt.md](../master-prompt.md) section 27, which [ROADMAP.md](../../ROADMAP.md) "Phase 4 and later" points to, and the milestone [ADR 0016](0016-daemon-crate-boundary-and-process-model.md) names for the session protocol.

## Alternatives

### ID format

- **UUID version 4 or 7 through the `uuid` crate.**
  It would add a package to the build for what 16 bytes from the operating system's generator and a fixed encoding give, and a bare UUID does not say which kind of entity it names.
  Rejected.
- **SQLite integer row IDs.**
  They are small, but they say nothing about the kind, they invite clients to read meaning into their order, and two state directories hand out the same numbers.
  Rejected.
- **An ID derived from a name, a path or a hash of the content.**
  ADR 0006 rules it out: renaming or moving would change identity, and two workspaces with the same name would collide.
  Rejected.
- **A kind prefix and a fixed-length body of time and random bits.**
  This is the chosen option.

### How non-reuse is guaranteed

- **Randomness alone.**
  80 random bits make a repeat very unlikely, but not impossible, and a deleted record's ID could in principle come back.
  Rejected as the only guarantee.
- **A counter per kind.**
  It never repeats inside one store, but it leaks how many entities exist and restarts at the same values in every state directory.
  Rejected.
- **A ledger of every minted ID that is never deleted from, checked on every mint.**
  This is the chosen option.

### Event sequence scope

- **One global sequence per store.**
  A client following one workspace would see gaps from every other workspace, and replaying one workspace would need a filter on a global stream.
  Rejected.
- **A sequence per session.**
  Workspace events, such as a rename, belong to no session.
  Rejected.
- **A sequence per workspace.**
  This is the chosen option.

## Choice

### ID format and wire form

An ID is the ASCII text `<prefix>_<body>`:

- the prefix names the kind of entity, from the table below;
- the body is exactly 26 characters of lowercase Crockford base32 (`0123456789abcdefghjkmnpqrstvwxyz`, that is `0-9` and `a-z` without `i`, `l`, `o` and `u`);
- the body encodes 128 bits: the low 48 bits of the Unix time in milliseconds of the mint, then 80 random bits from the operating system's generator (`getrandom::fill`);
- 26 characters carry 130 bits, so the first body character is at most `7`.

The text is the wire form: wherever an ID leaves the store, in the output of `noetaxisd` today and in the session protocol later, it is that exact string, compared byte for byte.
Parsing is strict: a wrong or unknown prefix, a missing `_`, a body of another length, an uppercase or excluded character, or a first body character above `7` is a structured error that names the expected kind.

| Kind | Prefix | Typed ID in `src/id.rs` | Minted in this milestone |
| --- | --- | --- | --- |
| Workspace | `ws` | `WorkspaceId` | Yes |
| Session | `ses` | `SessionId` | Yes |
| Block | `blk` | `BlockId` | Yes |
| Event | `evt` | `EventId` | Yes |
| Source | `src` | `SourceId` | No |
| Query | `qry` | none yet | No |
| Artifact | `art` | `ArtifactId` | No |
| Device | `dev` | none yet | No |
| Enrollment token | `enr` | none yet | No |

The prefixes are those of `IdKind::prefix`, and the ledger's `CHECK` constraint allows exactly these nine and requires an ID to start with its kind's prefix and `_`.
A `src_` ID names a registered source; it is unrelated to the source-qualified identifiers of `noetaxis_core::ident`, which spell a source's name.

### Opacity

IDs are opaque.
Nothing reads the time back from an ID, no order between IDs carries meaning, and no ID is derived from a name, a path, a client, a device or a window.
The time part only makes two mints in different milliseconds differ even if their random bits repeated.
A client stores and sends an ID as given and never builds or interprets one.

### Daemon-minted

Only the daemon mints IDs: the store mints the ID of every record it creates inside the write that creates it, and no store operation takes a caller-chosen ID for a new record.
Today the minting store is reached through `noetaxisd`, by its foreground run and its administrative commands, which are `noetaxisd` processes on the same state directory.
Parsing accepts an ID that already names an entity.
The typed IDs also have a public `mint`, which tests use to make IDs of records that do not exist; no store operation accepts such an ID for a new record.

### Non-reuse

Every minted ID is recorded in the ledger table `minted_ids` (primary key `id`), in the same transaction as the record it names.
Triggers refuse every update and delete of the ledger, and every entity table's `id` references it, with foreign keys enforced, so no entity can carry an ID that is not in the ledger.
A mint inserts its drawn ID with `ON CONFLICT (id) DO NOTHING`; when the ledger already holds it, the store draws again, up to `MINT_ATTEMPTS` (8) times, and then fails the write with `StoreError::MintExhausted` instead of reusing an ID.
So inside one store no ID is minted twice, not even the ID of a record that was deleted: the record's row can go, its ledger row cannot.
An ID drawn by a write that rolled back was never handed out, and its ledger row goes with the rollback.

Across state directories, uniqueness rests on the 80 random bits per millisecond, not on a ledger: two state directories never share one, so the same name created in two of them gets two different IDs, but that two stores never mint the same ID is a matter of probability.
A backup carries the ledger with it ([ADR 0017](0017-workspace-store-and-state-directory.md), "Backup and restore"), so a restored store never re-mints an ID of its own past.

### Blocks: type and version

A block's type, `sql` or `table`, is the variant of the configuration it is created with, and it is fixed for good.
No store operation changes it: `update_block_config` refuses a configuration of another type with `StoreError::BlockTypeFixed`, a trigger refuses an update of the `block_type` column, and a stored type and configuration are validated when read, so an unknown type or a configuration that does not fit it is reported as a corrupt store, never guessed at.
A block is created in an open session of its workspace, starts in the lifecycle state `draft` at version 1, and keeps its ID for life.
Its version advances by exactly one on every change of its configuration or of its lifecycle state (`draft`, `queued`, `running`, `completed`, `failed`, `cancelled`, `interrupted`), in the same write as that change and its event.
A configuration equal to the current one, or the state the block is already in, changes nothing: no version, no event.
This milestone records any move between lifecycle states and enforces no order among them.

### Event sequence

Each workspace has its own event sequence.
Its creation is event 1, and every later committed state transition of the workspace or of a session or block in it adds exactly one event with the next number.
The store reads and advances the workspace's `last_seq` inside the `BEGIN IMMEDIATE` transaction of the write, which holds SQLite's write lock, and `UNIQUE (workspace_id, seq)` backs it in the schema.
So the numbers of a workspace rise by exactly one per event, with no gap and no duplicate, across threads, across processes and across reopens of the store; a write that rolls back takes its number with it.
Events are never changed, which a trigger enforces.

Each event has an `evt_` ID, its workspace, its `seq`, a kind, the ID of the record it is about, a JSON payload and the time it was recorded.
The kinds of this milestone are `workspace.created`, `workspace.renamed`, `session.created`, `session.closed`, `block.created`, `block.config_updated` and `block.state_changed`; a transition that changes nothing records no event.

### Session close and retention

A session ends only by an explicit close, `Store::close_session`, reached as `noetaxisd session close <ID>` and as the `session close` control line of `noetaxisd run`.
Closing sets its state to `closed` with the time it closed and records a `session.closed` event; a `CHECK` constraint keeps the two consistent.
Closing an unknown session or one already closed is a structured error that changes nothing; a closed session is never reopened and takes no new block.
A session belongs to its workspace for its whole life, which a trigger enforces.
Closed sessions are retained indefinitely: no operation deletes a session, a workspace or an event, and `session list` and `workspace show` list closed sessions with open ones.

### ADR 0006's items left open for Phase 4

Each of the seven items, in the order ADR 0006 lists them, with its outcome:

1. **The ID format and its representation on the wire.**
   Decided here, in "ID format and wire form".
2. **The session protocol, its event schema, sequence numbers and replay semantics.**
   Sequence numbers are decided here, per workspace, in "Event sequence", and the stored event record here and in [ADR 0017](0017-workspace-store-and-state-directory.md).
   The protocol and the wire schema of events are deferred to the Phase 4 milestone that defines the session protocol ([ADR 0016](0016-daemon-crate-boundary-and-process-model.md); section 27, "Implement protocol negotiation"), because no listener or client exists yet and the wire schema will be versioned in the `noetaxis-protocol` crate that milestone creates.
   Replay semantics are deferred to the Phase 4 milestone "Implement snapshots and replay", because replay needs a snapshot, a cursor and an event retention policy, none of which exists yet; the per-workspace `seq` is what its cursor will build on.
3. **The persistence schema in the store of ADR 0005.**
   Decided in [ADR 0017](0017-workspace-store-and-state-directory.md), schema version 1.
4. **How finely state transitions are persisted.**
   Decided for workspaces, sessions and blocks: every transition is one event in the same transaction as the change.
   The execution states of queries, and so how much of a running query is durable, are deferred to the Phase 4 milestone that runs queries through sessions (section 27, "Implement workspaces and sessions"), because no query runs through a session yet; the `queries` table with its `interrupted` state is ready for it.
   Artifact files are deferred to the Phase 4 milestone "Implement artifact references", because no artifact is written yet.
   Terminal output is deferred to Phase 5, "Implement persistent PTY sessions", because no terminal exists in Phase 4.
5. **How and when sessions are closed and retained.**
   Decided here, in "Session close and retention".
6. **Ownership and access boundaries between users and devices.**
   Deferred to the Phase 4 milestone "Introduce secure local and remote authentication", because no client, listener or enrolled device exists yet; the `devices` and `enrollment_tokens` tables exist unused.
   [ADR 0025](0025-remote-transport-and-device-authentication.md) later decides device enrollment, authentication and revocation, and mints `dev_` and `enr_` IDs.
   Until then the only boundary is the operating system user who owns the 0700 state directory.
7. **Whether a library user that embeds the core without the daemon gets durable workspace identity, and who mints it.**
   Decided: no.
   `noetaxis-core` mints no workspace identity and holds no store, since [ADR 0016](0016-daemon-crate-boundary-and-process-model.md) keeps every daemon concern out of it.
   Durable identity exists only in the store of a state directory, and that store is its only minter.

## Trade-offs

A prefixed text ID is longer than a 16-byte binary one, 29 to 30 bytes, in every row, index and message, in exchange for being readable as to its kind and safe to log and paste.
The ledger costs one more row and index entry per minted ID, events included, and it grows forever; that is what makes non-reuse a guarantee rather than a probability inside a store.
A sequence per workspace serializes the writes of one workspace on its `last_seq` row, which the store's single writer already does.
Retaining every closed session and every event keeps history complete, with storage growing without bound until a retention policy exists.

## Limitations

- Uniqueness across state directories, and between a restored backup and the store it came from once both mint again, is probabilistic, from 80 random bits per millisecond.
- The `qry`, `dev` and `enr` kinds have a prefix and a ledger kind but no typed ID yet; the milestones that use them add one.
  `DeviceId` and `EnrollmentTokenId` are added with [ADR 0025](0025-remote-transport-and-device-authentication.md).
- The event schema is that of the store; no wire schema, snapshot, replay cursor or broadcast exists yet.
- Block lifecycle states are recorded without an enforced order, and no command-line surface for blocks exists.
- No retention policy exists for closed sessions or events.

## Reversibility

No ID has been issued by a release yet, so the format can still change at no cost.
After a release, IDs appear in stored records, events, client caches and logs, so the format becomes hard to change; adding a new kind with a new prefix stays cheap, since parsing is per kind.
The per-workspace sequence is part of what clients will replay from, so changing its scope after the protocol ships would break them.
Adding a retention policy later is a new rule on top of today's "keep everything", which breaks no reader; deleting history cannot be undone.

## Evidence

- `crates/noetaxis-daemon/src/id.rs`, its module documentation and its unit tests: `each_kind_has_its_own_prefix` (the nine prefixes of the table above, in order, all distinct), `many_minted_ids_are_distinct` (100,000 mints), `minted_ids_parse_back_to_themselves`, `encoding_puts_time_then_random_bits_in_fixed_width` and `parse_refuses_another_kind_and_malformed_bodies`.
- `crates/noetaxis-daemon/tests/store.rs`: `ids_carry_their_kind_prefix`, `workspace_ids_never_depend_on_the_name_or_the_state_directory` (same name twice in one store and once in another, three different IDs, none containing the name, and a rename that keeps the ID), `a_deleted_record_id_and_every_earlier_id_are_never_minted_again` (the ledger refuses to forget a deleted session's ID, and 1,200 later mints across a reopen are distinct and new), `blocks_keep_their_type_and_id_and_advance_their_version_only_on_a_change`, `a_block_needs_an_open_session_of_its_workspace`, `a_stored_block_type_and_configuration_are_validated_on_read`, `sessions_are_created_listed_and_closed_and_stay_recorded_as_closed`, `closing_an_unknown_or_closed_session_is_a_distinct_error`, `every_transition_writes_exactly_one_event_with_the_next_sequence_number`, `each_workspace_has_its_own_sequence_that_continues_across_a_reopen`, `concurrent_writers_never_duplicate_or_skip_a_sequence_number` and `a_write_failed_after_its_event_leaves_neither_state_nor_event`.
- `crates/noetaxis-daemon/tests/process.rs`: `workspace_and_session_commands_work_end_to_end_and_persist_across_processes` and `commits_of_a_daemon_survive_its_sigkill_and_a_restart_shows_them_unchanged`, which show IDs and sequence numbers continuing across processes and across a SIGKILL.
- All of these pass under `cargo test -p noetaxis-daemon`.
- `getrandom` 0.4.4 and how it draws bytes on macOS and Linux: [technology-evaluation.md](../architecture/technology-evaluation.md) section 12.
- [ADR 0006](0006-workspace-session-block-identity.md), "Left open for Phase 4"; [master-prompt.md](../master-prompt.md) section 27, the Phase 4 items used as milestone names; [ADR 0016](0016-daemon-crate-boundary-and-process-model.md), the session protocol milestone and the `noetaxis-protocol` crate.
