# Architecture decision records

Each record states one decision with its context, alternatives, choice, trade-offs, limitations, reversibility and evidence.
Upstream facts in these records come from [technology-evaluation.md](../architecture/technology-evaluation.md), and facts about the TypeScript implementation from [audit.md](../migration/audit.md) and [datactx-format.md](../migration/datactx-format.md).

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-rust-core-typescript-oracle.md) | Rust core with the TypeScript implementation as oracle | Accepted (2026-12-15), superseded by 0026 as far as it keeps the TypeScript oracle in the repository |
| [0002](0002-initial-crate-boundaries.md) | Initial crate boundaries | Accepted (2026-12-15) |
| [0003](0003-arrow-data-plane-and-version-pin.md) | Arrow data plane and Arrow version pin | Accepted (2026-12-15) |
| [0004](0004-connector-strategy-adbc-deferred.md) | Connector strategy, with ADBC deferred | Accepted (2026-12-15) |
| [0005](0005-sqlite-wal-persistence.md) | SQLite in WAL mode for workspace metadata | Accepted (2026-12-15) |
| [0006](0006-workspace-session-block-identity.md) | Workspace, session and block identity, and the durability boundary | Accepted (2026-12-15) |
| [0007](0007-embedded-duckdb.md) | Embedded DuckDB for local files | Accepted (2026-12-15), amended by 0008 |
| [0008](0008-execution-routing.md) | Execution routing | Accepted (2026-12-15) |
| [0009](0009-postgresql-connector.md) | Native PostgreSQL connector | Accepted (2026-12-15) |
| [0010](0010-intelligence-engine-boundary.md) | Intelligence engine boundary, profiling SQL and the profile and discover commands | Accepted (2026-12-16) |
| [0011](0011-semantic-layer-and-engine-evaluation.md) | Semantic layer, curation, term resolution, metric compilation and the engine evaluation commands | Accepted (2026-12-16) |
| [0012](0012-profiling-dialect-layer-and-resource-budget.md) | Profiling dialect layer, row budget, observations and declared relationships | Accepted (2026-12-16) |
| [0013](0013-data-context-graph-model-and-storage.md) | Data Context Graph model and storage | Accepted (2026-12-16), amended by 0022 |
| [0014](0014-knowledge-status-and-revision-semantics.md) | Knowledge status and revision semantics | Accepted (2026-12-16) |
| [0015](0015-datactx-import-and-portable-graph-export.md) | `.datactx` import and portable graph export | Accepted (2026-12-16) |
| [0016](0016-daemon-crate-boundary-and-process-model.md) | Daemon crate boundary and process model | Accepted (2026-12-17) |
| [0017](0017-workspace-store-and-state-directory.md) | Workspace store and state directory | Accepted (2026-12-17) |
| [0018](0018-identity-format-and-event-sequence.md) | Identity format and event sequence | Accepted (2026-12-17), amended by 0024 |
| [0019](0019-local-transport-and-local-authentication.md) | Local transport and local authentication | Accepted (2026-12-17) |
| [0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md) | Event stream, snapshot, replay, idempotency and retention | Accepted (2026-12-17), amended by 0024 |
| [0021](0021-credentials-and-secret-storage.md) | Credentials and secret storage | Accepted (2026-12-17) |
| [0022](0022-workspace-graph-location.md) | Workspace graph location | Accepted (2026-12-17), amends 0013 |
| [0023](0023-artifact-storage-and-portable-export.md) | Artifact storage and portable export | Accepted (2026-12-17) |
| [0024](0024-execution-states-recovery-and-shutdown.md) | Execution states, recovery and shutdown | Accepted (2026-12-17), amends 0018 and 0020, amended in the remote access milestone (2026-12-17) |
| [0025](0025-remote-transport-and-device-authentication.md) | Remote transport and device authentication | Accepted (2026-12-17) |
| [0026](0026-retire-the-typescript-oracle.md) | Retire the TypeScript oracle | Accepted (2026-12-18), amended 2026-12-19 |
| [0027](0027-phase-5-crate-boundary.md) | Phase 5 crate boundary | Accepted (2026-12-18) |
| [0028](0028-pty-host-and-terminal-emulation.md) | PTY host and terminal emulation | Accepted (2026-12-18), amended by 0040 |
| [0029](0029-rust-version-1-96.md) | Workspace rust-version 1.96 | Accepted (2026-12-18) |
| [0030](0030-protocol-read-operations-for-discovery.md) | Protocol read operations for discovery | Accepted (2026-12-18) |
| [0031](0031-mcp-server-placement-and-transport.md) | MCP server placement and transport | Accepted (2026-12-18) |
| [0032](0032-mcp-agent-identity-and-attribution.md) | MCP agent identity and attribution | Accepted (2026-12-18) |
| [0033](0033-mcp-read-tools-and-output-bounds.md) | MCP read tools and output bounds | Accepted (2026-12-18) |
| [0034](0034-agent-request-identification-and-attribution.md) | Agent request identification and attribution | Accepted (2026-12-18) |
| [0035](0035-artifact-provenance.md) | Artifact provenance | Accepted (2026-12-18), amended by 0041 |
| [0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) | The agent query operation is additive to protocol version 1 | Accepted (2026-12-18) |
| [0037](0037-query-policy-engine.md) | The query policy engine | Accepted (2026-12-18) |
| [0038](0038-mcp-query-tools.md) | MCP query tools | Accepted (2026-12-18) |
| [0039](0039-policy-and-approvals.md) | Policy and approvals | Accepted (2026-12-19) |
| [0040](0040-persistent-terminal-blocks.md) | Persistent terminal blocks | Accepted (2026-12-19), amends 0028 |
| [0041](0041-claude-code-adapter.md) | The Claude Code adapter and Agent blocks | Accepted (2026-12-19), amends 0035 |

A status names the records that amend a record and the records it amends, as its `Status:` line does.
The notes of 2026-12-18 under the status of [0005](0005-sqlite-wal-persistence.md), [0006](0006-workspace-session-block-identity.md) and [0013](0013-data-context-graph-model-and-storage.md) say which Phase 4 records validated, completed or amended them.

## Phase 4 decision topics

Each of the eight decision topics the Phase 4 specification asks a record for, and the records that decide it:

| Topic | Records |
| --- | --- |
| Crate boundary and process model | [0016](0016-daemon-crate-boundary-and-process-model.md) |
| Workspace store schema, migrations and WAL settings, validating 0005 | [0017](0017-workspace-store-and-state-directory.md) |
| ID format and lifecycle, completing 0006's "Left open for Phase 4" | [0018](0018-identity-format-and-event-sequence.md), with the execution states of queries in [0024](0024-execution-states-recovery-and-shutdown.md) |
| Credentials and secret storage | [0021](0021-credentials-and-secret-storage.md) |
| Transport, local and remote authentication and device enrollment | [0019](0019-local-transport-and-local-authentication.md) (local), [0025](0025-remote-transport-and-device-authentication.md) (remote and devices) |
| Event stream, snapshot, replay, idempotency and retention | [0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md) |
| Artifact storage and quotas | [0023](0023-artifact-storage-and-portable-export.md) |
| Graph location, amending 0013 | [0022](0022-workspace-graph-location.md) |

## Phase 5 MCP server decision topics

Each decision the milestone that adds the MCP server asks a record for, and the record that decides it:

| Topic | Records |
| --- | --- |
| MCP server placement, in the CLI and never on the daemon crate | [0031](0031-mcp-server-placement-and-transport.md), following [0027](0027-phase-5-crate-boundary.md) |
| Transport, stdio, and against Streamable HTTP for now | [0031](0031-mcp-server-placement-and-transport.md) |
| Agent identity and attribution of an MCP connection | [0032](0032-mcp-agent-identity-and-attribution.md) |
| The tool set, each tool's output bounds and the error shape | [0033](0033-mcp-read-tools-and-output-bounds.md) |
| The protocol change, additive to version 1 | [0030](0030-protocol-read-operations-for-discovery.md) |

## Phase 5 agent query decision topics

Each decision the milestone that lets an agent run a query over MCP asks a record for, and the record that decides it:

| Topic | Records |
| --- | --- |
| How the daemon identifies an agent request and attributes it, never by the self-reported name alone | [0034](0034-agent-request-identification-and-attribution.md), extending [0032](0032-mcp-agent-identity-and-attribution.md) |
| The provenance of an artifact: the agent, the session and the producing query | [0035](0035-artifact-provenance.md), extending [0023](0023-artifact-storage-and-portable-export.md) |
| The protocol change, additive to version 1 | [0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) |
| The policy engine, its first rules, its defaults, and denied or capped per limit | [0037](0037-query-policy-engine.md) |
| The query tools, the idempotency key, the preview and page caps and the wait | [0038](0038-mcp-query-tools.md), extending [0033](0033-mcp-read-tools-and-output-bounds.md) |

## Phase 5 approval decision topics

Each decision the milestone that adds approvals and semantic correction proposals asks a record for, and the record that decides it:

| Topic | Records |
| --- | --- |
| The policy outcomes allow, deny and needs approval, per-workspace rules and their safe defaults | [0039](0039-policy-and-approvals.md), beside [0037](0037-query-policy-engine.md) |
| The approval entity, its transitions, idempotency and refusals, who decides, the deny-only timeout and restart | [0039](0039-policy-and-approvals.md) |
| The correction proposal's path to the single decision path of the graph | [0039](0039-policy-and-approvals.md), through [0014](0014-knowledge-status-and-revision-semantics.md) and the order of [0022](0022-workspace-graph-location.md) |
| The Claude Code allow list and the terminal input grant | [0039](0039-policy-and-approvals.md) |
| The protocol change, additive to version 1 | [0039](0039-policy-and-approvals.md), following [0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) |

## Phase 5 terminal block decision topics

Each decision the milestone that adds persistent Terminal blocks asks a record for, and the record that decides it:

| Topic | Records |
| --- | --- |
| The snapshot and output stream transport, and the output offset a snapshot carries so snapshot plus stream has no gap and no duplicate | [0040](0040-persistent-terminal-blocks.md) |
| The wire form of a snapshot and what "exact screen" means | [0040](0040-persistent-terminal-blocks.md), beside the `Screen` of [0028](0028-pty-host-and-terminal-emulation.md) |
| Input arbitration between clients, resize precedence and the remote input grant | [0040](0040-persistent-terminal-blocks.md), enforcing the grant of [0039](0039-policy-and-approvals.md) |
| The scrollback caps, the drop record and the environment allowlist | [0040](0040-persistent-terminal-blocks.md) |
| Persistence cadence and restart behavior | [0040](0040-persistent-terminal-blocks.md), following [0024](0024-execution-states-recovery-and-shutdown.md) |
| The protocol change, additive to version 1 | [0040](0040-persistent-terminal-blocks.md), following [0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) |

## Phase 5 Claude Code adapter decision topics

Each decision the milestone that adds the Claude Code adapter and Agent blocks asks a record for, and the record that decides it:

| Topic | Records |
| --- | --- |
| The interface to Claude Code, the verified version and every flag with its source | [0041](0041-claude-code-adapter.md) |
| The stream-json messages relied on, one process per turn and the resume option | [0041](0041-claude-code-adapter.md) |
| The permission mechanism and the Claude Code allow list it enforces | [0041](0041-claude-code-adapter.md), enforcing the allow list of [0039](0039-policy-and-approvals.md) |
| The child's environment and what the adapter never does | [0041](0041-claude-code-adapter.md), following the allowlist of [0040](0040-persistent-terminal-blocks.md) |
| States, restart and shutdown | [0041](0041-claude-code-adapter.md), following [0024](0024-execution-states-recovery-and-shutdown.md) |
| Which principals drive an Agent block, and its residual risk | [0041](0041-claude-code-adapter.md) |
| The Agent block named as the origin of an artifact | [0041](0041-claude-code-adapter.md), amending [0035](0035-artifact-provenance.md) |
| The protocol change, additive to version 1 | [0041](0041-claude-code-adapter.md), following [0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) |
