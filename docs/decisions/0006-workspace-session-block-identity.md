# ADR 0006: Workspace, session and block identity, and the durability boundary

Status: Accepted (2026-12-15)

Note (2026-12-17): [ADR 0018](0018-identity-format-and-event-sequence.md) fixes the ID format, the event sequence and session close and retention, and decides or defers each item of "Left open for Phase 4".

Note (2026-12-18): Phase 4 completed the "Left open for Phase 4" list below.
[ADR 0018](0018-identity-format-and-event-sequence.md) decides the ID format and its wire form, the per-workspace event sequence, the persistence of workspace, session and block transitions, session close and retention, and that the core without the daemon mints no durable identity.
[ADR 0024](0024-execution-states-recovery-and-shutdown.md) decides the execution states of queries and their transitions, the startup recovery that records every queued or running query as interrupted without re-running it, and the graceful shutdown, and amends ADR 0018 for the one transaction that completes a query.
The other items are decided by [ADR 0017](0017-workspace-store-and-state-directory.md) (the store schema), [ADR 0019](0019-local-transport-and-local-authentication.md) and [ADR 0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md) (the session protocol, its event schema and replay), [ADR 0023](0023-artifact-storage-and-portable-export.md) (artifact files) and [ADR 0025](0025-remote-transport-and-device-authentication.md) (devices and their access).
Terminal output stays deferred to Phase 5, since Phase 4 has no terminal.
The cross-device cases this record's "Limitations" expects now exist and are listed in [cross-device-tests.md](../cross-device-tests.md), the daemon restart with `kill -9` of `noetaxisd` among them.
An execution host restart is covered only by that `kill -9` restart and the `synchronous` reasoning of ADR 0017, and that state survives a host power loss stays not verified.

## Context

The master prompt requires that each workspace, session, block, query and artifact have a stable identity, that workspace persistence be independent of application windows, that persistent state be separated from transient presentation state, and that several clients can present the same workspace with different layouts (section 11).
Each block must carry a stable identifier, a type, a lifecycle state, persistent configuration, artifact references, execution state where applicable, and version information (section 12).
The execution host daemon, `noetaxisd`, owns workspace and session lifecycle, active execution, agent processes, terminal sessions and database connections (section 13).
The same section asks that six failure cases be distinguished (client disconnection, network interruption, client process termination, daemon restart, execution host restart, execution host failure), that no promise be made that running processes or database queries survive daemon termination or host reboot, and that the design state which state is durable, which operations can be resumed, and which must be restarted.
Section 22 lists workspaces, sessions, blocks and events among the entities to persist, and ADR 0005 chooses where they will be stored.
`ROADMAP.md` places the daemon, workspaces, sessions, events and replay in Phase 4, and the master prompt asks that session boundaries be defined early rather than retrofitted.
The TypeScript oracle has no workspace or session concept: each command is one process with an in-memory DuckDB and a single connection ([audit.md](../migration/audit.md) section 6), and its only persistent state is a `.datactx/` directory located by folder path ([datactx-format.md](../migration/datactx-format.md) "Location rules").
The master prompt's "Rex" is identified, with high but not absolute confidence, as Rex by Superlogical, whose sessions run on a Rex Server, persist through disconnects and can be resumed from another device ([technology-evaluation.md](../architecture/technology-evaluation.md) section 11).
Rex is a design reference only, not a dependency: its software license is not verified, and its protocol specification and that protocol's license are not verified (section 11).

## Alternatives

### Identity from location or name

A workspace would be identified by a folder path, as `.datactx/` is today, and a session or block by a name a client chooses.
Moving or renaming a folder would then change identity, and two clients choosing the same name would collide.

### Identity minted by clients

Each client would generate identifiers for what it creates.
This would make the daemon accept identity from outside, so the authority over lifecycle that section 13 gives the daemon would be split across every device.

### Session tied to a client connection or window

A session would end when the client that opened it disconnects or closes its window.
This contradicts the master prompt's rule that a disconnected client must not terminate an active session.

### Promise that running work survives a daemon restart

The daemon would checkpoint and restore running terminal programs, agent processes and database queries.
The master prompt explicitly forbids making that promise, and a query running inside an external database cannot be restored from the host.

### Daemon-minted identity with an explicit durability boundary

This is the chosen option.

## Choice

### Identity

- A **workspace** is identified by a workspace ID that the daemon mints when the workspace is created.
  Its display name, its location on disk and the data sources it references are attributes, and changing them does not change the ID.
- A **session** is identified by a session ID that the daemon mints when the session is created.
  A session belongs to exactly one workspace for its whole life.
  Attaching or detaching a client neither creates nor ends a session; a session ends only by an explicit close.
- A **block** is identified by a block ID that the daemon mints when the block is created.
  A block belongs to exactly one workspace and records the session it was created in.
  Its type is fixed at creation; changes to its configuration or content advance its version, not its ID.
- Queries and artifacts also receive daemon-minted IDs under the same rules, as section 11 requires; their attributes are left to Phase 4.

The daemon is the only party that mints these IDs.
A client asks the daemon to create a workspace, session or block, and receives the ID in reply.
IDs are opaque and never reused, and they are never derived from a path, a name, a client, a device or a window.

Identity is independent of client windows and layout.
Which blocks a client shows, how they are arranged and at what size is presentation state that belongs to the client, not to the workspace.
Two clients can present the same workspace with different layouts, and closing a window or detaching a client changes no workspace, session or block identity.

### Durability boundary

"Durable" means persisted by the daemon before the event and available after it.
"Resumed" means continued from durable state without running the work again.
"Restarted" means run again from its start, as a new execution.

| Event | Durable | Continues or can be resumed | Must be restarted |
| --- | --- | --- | --- |
| Client disconnect, network interruption or client process termination | Everything; the daemon is not affected | All running work keeps running on the host; the client reattaches to the same session by its ID and catches up from durable state | Nothing |
| Daemon restart, graceful or crash | Workspace, session and block records and their IDs; completed operations, their results and artifact references; every state transition persisted before the stop | Sessions, which clients reattach to by the same ID; completed results and artifacts; an agent conversation, from its persisted transcript, in a new agent process | In-flight database queries, running terminal programs and agent processes, and open database connections |
| Execution host restart | The same as a daemon restart, for state persisted before the host went down | The same as a daemon restart | The same as a daemon restart |
| Execution host failure that loses its storage | Only what was backed up or exported | Restore from a backup or export | Everything not in the backup |

There is no promise that running processes or in-flight database queries survive daemon termination or host restart.
After a daemon restart, every operation that was running when the daemon stopped is recorded in an explicit interrupted state, and is never shown as still running or as completed.
Re-running an interrupted query is an explicit action by a person or an agent, never an automatic re-execution.
On a graceful shutdown the daemon will persist pending state transitions and mark running work as interrupted before it exits.

### Left open for Phase 4

- The ID format and its representation on the wire.
- The session protocol, its event schema, sequence numbers and replay semantics.
- The persistence schema in the store of ADR 0005.
- How finely state transitions are persisted, and so how much of a running block's progress (for example terminal output) is durable.
- How and when sessions are closed and retained.
- Ownership and access boundaries between users and devices.
- Whether a library user that embeds the core without the daemon gets durable workspace identity, and who mints it.

## Trade-offs

Making the daemon the only minting authority means a client cannot create a workspace, session or block while it cannot reach its host; this matches the continuity model of reconnecting to the host that owns the state, but it rules out offline creation on a client.
Opaque IDs are stable but not readable, so every entity also needs a display name.
Declaring running work lost on a daemon restart is honest but means a long query or agent step has to be re-run after a crash.
Keeping layout out of the workspace means a client that wants the same arrangement on another device has to store it itself.

## Limitations

None of this is implemented; it is the contract Phase 4 builds to.
The durability column depends on the store of ADR 0005, whose crash-safety and durability properties in WAL mode are not verified.
The design draws on Rex only as described in [technology-evaluation.md](../architecture/technology-evaluation.md) section 11; Rex's license and protocol are not verified, so nothing from Rex is reused.
The cross-device cases in master prompt section 26 (disconnect during a query, reattachment, daemon and host restart recovery) are the tests that will show whether the boundary holds; none of them exists yet.

## Reversibility

Before Phase 4 ships, every rule here can change at no cost, since no ID has been issued.
After it ships, the identity rules are hard to change, because IDs will appear in persisted records, event streams and client caches.
The durability boundary is asymmetric: making more operations resumable later breaks no one, while making fewer resumable breaks a promise, so the boundary starts conservative.

## Evidence

- [master-prompt.md](../master-prompt.md) section 11 "Persistent Workspace Architecture": stable identity for workspaces, sessions, blocks, queries and artifacts, independence from windows, and per-client layouts.
- [master-prompt.md](../master-prompt.md) section 12 "Workspace Blocks": a block's identifier, type, lifecycle state, configuration and version information.
- [master-prompt.md](../master-prompt.md) section 13 "Execution Host and Daemon": the daemon owns lifecycle, the six failure cases, no promise that running processes or queries survive daemon termination, and durable, resumable and restarted operations.
- [master-prompt.md](../master-prompt.md) section 22 "Persistence Architecture": workspaces, sessions, blocks and events as persisted entities.
- [master-prompt.md](../master-prompt.md) section 4 and section 26: a disconnected client does not terminate a session, and the cross-device recovery cases to validate.
- [master-prompt.md](../master-prompt.md) section 34: the persistent workspace and session boundaries are defined early.
- [ROADMAP.md](../../ROADMAP.md) "Phases": the daemon, workspaces, sessions, events and replay are Phase 4.
- [audit.md](../migration/audit.md) section 6: the TypeScript oracle runs each command as one process with an in-memory database, with no session state.
- [datactx-format.md](../migration/datactx-format.md) "Location rules": the oracle's persistent state is located by folder path.
- [technology-evaluation.md](../architecture/technology-evaluation.md) section 11 "Rex": Rex sessions persist through disconnects and resume from another device; Rex is a design reference, and its license and protocol are not verified.
