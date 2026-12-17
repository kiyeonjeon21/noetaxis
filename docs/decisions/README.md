# Architecture decision records

Each record states one decision with its context, alternatives, choice, trade-offs, limitations, reversibility and evidence.
Upstream facts in these records come from [technology-evaluation.md](../architecture/technology-evaluation.md), and facts about the TypeScript implementation from [audit.md](../migration/audit.md) and [datactx-format.md](../migration/datactx-format.md).

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-rust-core-typescript-oracle.md) | Rust core with the TypeScript implementation as oracle | Accepted (2026-12-15) |
| [0002](0002-initial-crate-boundaries.md) | Initial crate boundaries | Accepted (2026-12-15) |
| [0003](0003-arrow-data-plane-and-version-pin.md) | Arrow data plane and Arrow version pin | Accepted (2026-12-15) |
| [0004](0004-connector-strategy-adbc-deferred.md) | Connector strategy, with ADBC deferred | Accepted (2026-12-15) |
| [0005](0005-sqlite-wal-persistence.md) | SQLite in WAL mode for workspace metadata | Accepted (2026-12-15) |
| [0006](0006-workspace-session-block-identity.md) | Workspace, session and block identity, and the durability boundary | Accepted (2026-12-15) |
| [0007](0007-embedded-duckdb.md) | Embedded DuckDB for local files | Accepted (2026-12-15) |
| [0008](0008-execution-routing.md) | Execution routing | Accepted (2026-12-15) |
| [0009](0009-postgresql-connector.md) | Native PostgreSQL connector | Accepted (2026-12-15) |
| [0010](0010-intelligence-engine-boundary.md) | Intelligence engine boundary, profiling SQL and the profile and discover commands | Accepted (2026-12-16) |
| [0011](0011-semantic-layer-and-engine-evaluation.md) | Semantic layer, curation, term resolution, metric compilation and the engine evaluation commands | Accepted (2026-12-16) |
| [0012](0012-profiling-dialect-layer-and-resource-budget.md) | Profiling dialect layer, row budget, observations and declared relationships | Accepted (2026-12-16) |
| [0013](0013-data-context-graph-model-and-storage.md) | Data Context Graph model and storage | Accepted (2026-12-16) |
| [0014](0014-knowledge-status-and-revision-semantics.md) | Knowledge status and revision semantics | Accepted (2026-12-16) |
| [0015](0015-datactx-import-and-portable-graph-export.md) | `.datactx` import and portable graph export | Accepted (2026-12-16) |
| [0016](0016-daemon-crate-boundary-and-process-model.md) | Daemon crate boundary and process model | Accepted (2026-12-17) |
| [0017](0017-workspace-store-and-state-directory.md) | Workspace store and state directory | Accepted (2026-12-17) |
| [0018](0018-identity-format-and-event-sequence.md) | Identity format and event sequence | Accepted (2026-12-17) |
| [0019](0019-local-transport-and-local-authentication.md) | Local transport and local authentication | Accepted (2026-12-17) |
| [0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md) | Event stream, snapshot, replay, idempotency and retention | Accepted (2026-12-17) |
| [0021](0021-credentials-and-secret-storage.md) | Credentials and secret storage | Accepted (2026-12-17) |
| [0022](0022-workspace-graph-location.md) | Workspace graph location | Accepted (2026-12-17), amends 0013 |
| [0023](0023-artifact-storage-and-portable-export.md) | Artifact storage and portable export | Accepted (2026-12-17) |
| [0024](0024-execution-states-recovery-and-shutdown.md) | Execution states, recovery and shutdown | Accepted (2026-12-17), amends 0018 and 0020 |
| [0025](0025-remote-transport-and-device-authentication.md) | Remote transport and device authentication | Accepted (2026-12-17) |
