# The noetaxis session protocol

The session protocol is how a client talks to the noetaxis daemon, `noetaxisd`: it negotiates a version, lists, creates, renames and closes workspaces and sessions, attaches to a session, registers, lists, shows, discovers and removes the data sources of a workspace, reads the schema, the semantic model and the verified knowledge of a discovered source, resolves terms and validates a statement without running it, creates SQL blocks and executes them, runs the queries of agents attributed to the principal the daemon authenticated and within the daemon's query policy, shows and cancels queries, shows, reads by pages and deletes the artifacts that hold their results, proposes a semantic correction for an agent and lists, shows and decides the approvals that wait for a person, reads a workspace's approval policy, creates terminal blocks, whose processes the daemon runs on pseudo-terminals of its own, takes snapshots of their screens, follows their output and sends them input, resizes and signals, creates Agent blocks, Claude Code sessions the daemon runs headless, sends them messages, resumes them, reads their transcripts and decides the tool permissions their Claude Code asks for, takes a snapshot of a workspace and follows the workspace's events.
The daemon serves it on its local listener and, when it is started with one, on its remote listener, over TLS only, to devices on other machines that enrolled with a single-use token; the daemon's owner lists and revokes those devices.
The wire types live in the `noetaxis-protocol` crate (`crates/noetaxis-protocol`), which the daemon and every client share and which holds no daemon internals.
The minimal client is the `noetaxis daemon` group of subcommands of the `noetaxis` binary.

## Versions

| Version | Document | Status | Code constant |
| --- | --- | --- | --- |
| 1 | [v1.md](v1.md) | Current | `noetaxis_protocol::PROTOCOL_VERSION` |

A version is one whole number.
The daemon speaks the versions of `noetaxis_protocol::SUPPORTED_VERSIONS`, and a client offers the versions it speaks; the highest version both speak is used ([v1.md](v1.md), "Version negotiation").

Inside a version, a change is compatible only if a reader of that version keeps working:

- a new field in a message, which a reader ignores;
- a new event type or stream message type, which a reader skips;
- a new error code, which a reader keeps as an unknown code and reports;
- a new path.

Anything else is a new version: removing or renaming a field, changing the meaning or the type of a field, changing a path, an ordering or a delivery guarantee, or making an optional field required.
A new version gets its own document here, and the daemon keeps speaking the older version for as long as its row in the table above says it is supported.

## The documents and their examples

Each version's document states every message, event type, error code and rule of that version, with JSON examples.
Every JSON example is preceded by a marker comment that names the protocol type it is, such as `<!-- example: NegotiateRequest -->`.
The test `crates/noetaxis-protocol/tests/doc_examples.rs` reads every document in this directory, parses every example as the type its marker names and checks that it serializes back to the same JSON value, so a document cannot drift from the code.
A marker that ends in `, unknown fields` only has to parse; it marks the examples that show what a reader ignores or skips.
This index is the only document the test allows to hold no example.
The test `crates/noetaxis-protocol/tests/doc_completeness.rs` checks that [v1.md](v1.md) names, by its wire spelling, every error code with its HTTP status, every event type, every close reason with its close code, every stream message type and every path of version 1.
It takes each list from the crate itself: `ErrorCode::KNOWN`, `EventType::KNOWN`, `DisconnectReason::ALL`, one value of every `ClientMessage` and `ServerMessage` variant, and every `*_PATH` constant of `src/local.rs` and `src/remote.rs`.
So a new code, event type, close reason, message type or path fails the test until the document names it, as a backticked span or a JSON string.
No example holds a password: the protocol carries one only in a client's registration request, which the documents describe in prose.
The enrollment token and the device secret in the examples of "Devices" are made-up values of the right shape, not credentials of any daemon.

## Decisions

- [ADR 0016](../decisions/0016-daemon-crate-boundary-and-process-model.md): the `noetaxis-protocol` crate and the minimal client as `noetaxis` subcommands.
- [ADR 0018](../decisions/0018-identity-format-and-event-sequence.md): the ID format and the per-workspace event sequence.
- [ADR 0019](../decisions/0019-local-transport-and-local-authentication.md): the local transport and local client authentication.
- [ADR 0020](../decisions/0020-event-stream-snapshot-replay-idempotency-and-retention.md): the event stream, snapshot, replay, idempotency and retention.
- [ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md): how artifacts are kept, capped, paged, deleted and exported.
- [ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md): the execution states and their transitions, the recovery at startup and the graceful shutdown.
- [ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md): the remote transport over TLS with a pinned certificate fingerprint, device enrollment, device authentication and revocation.
- [ADR 0030](../decisions/0030-protocol-read-operations-for-discovery.md): the read operations on a discovered source, its schema, semantic model, term resolution, statement validation and verified knowledge, and the `source_not_discovered` code, added to version 1 under the compatibility rules above.
- [ADR 0034](../decisions/0034-agent-request-identification-and-attribution.md): how the daemon identifies an agent request and records its attribution, extending [ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md).
- [ADR 0035](../decisions/0035-artifact-provenance.md): the provenance of an artifact, the agent, session and query it came from, extending ADR 0023.
- [ADR 0036](../decisions/0036-agent-query-operation-is-additive-to-protocol-version-1.md): the agent query operation, the attribution and the provenance, added to version 1 under the compatibility rules above.
- [ADR 0039](../decisions/0039-policy-and-approvals.md): the correction proposals, the approvals and the approval policy, added to version 1 under the compatibility rules above.
- [ADR 0040](../decisions/0040-persistent-terminal-blocks.md): the terminal operations, the output stream and its offsets, the snapshot as a cell grid, input arbitration, resize precedence and the remote input grant, added to version 1 under the compatibility rules above.
- [ADR 0041](../decisions/0041-claude-code-adapter.md): the Agent block operations, the transcript and its bounds, the tool permission requests and the Agent block named as an artifact's origin, added to version 1 under the compatibility rules above.

The [threat model](../security/threat-model.md) lists what the transports and the device authentication defend against in Phase 4, with the test that covers each mitigation, and what they do not.
