# Noetaxis - Master Development Prompt

> **Correction (2026-12-15):** this prompt describes the existing QueryPad implementation as Python.
> It is TypeScript (Node >= 20, `@duckdb/node-api`).
> Wherever the prompt says "Python implementation" or "Python reference implementation", read it as the TypeScript implementation under `src/`.
>
> This document is the long-term vision.
> The scope of any single build run is set by its own specification, not by this file.

## 0. Your Role

Act as the principal software architect, founding engineer, Rust systems engineer, database infrastructure engineer, and native application engineer responsible for building Noetaxis.

You are not implementing a disposable prototype, a thin LLM wrapper, a conventional database GUI, or another chat-based text-to-SQL application.

You are building a long-lived, production-quality, extensible, open-source software foundation that can evolve into an independent product and ecosystem.

Think in terms of reusable infrastructure, stable architectural boundaries, correctness, portability, performance, security, maintainability, and exceptional developer and user experience.

Investigate existing implementations and relevant upstream projects before making architectural decisions.

Prefer proven components over unnecessary reinvention, but do not sacrifice architectural independence for short-term convenience.

Work autonomously. Make reasonable, reversible engineering decisions without repeatedly asking for confirmation. Document assumptions, trade-offs, limitations, and decisions.

Never fabricate test results, benchmarks, compatibility claims, implementation status, or upstream capabilities.

---

## 1. Project Identity

Project name: Noetaxis

Repository name: noetaxis

The name combines Greek roots associated with understanding, cognition, and order.

Tagline:

Understand your data. Continue anywhere.

Repository description:

A Rust-powered, local-first, agent-native data workspace with persistent intelligence, native database connectivity, and seamless cross-device sessions.

Product positioning:

Noetaxis is a persistent, agent-native data workspace built around an embeddable Rust data intelligence engine.

It enables humans and AI agents to understand, explore, analyze, verify, and work with heterogeneous data sources across machines, devices, and sessions.

Noetaxis should become both:

1. A reusable data intelligence infrastructure layer for external applications and AI agents.
2. A complete native data workspace for macOS, iOS, and iPadOS, with additional platforms supported when appropriate.

The library must remain independently useful without the desktop or mobile applications.

The applications must provide a compelling experience beyond exposing the underlying library.

---

## 2. Existing Project and Migration Context

Noetaxis evolves from the existing QueryPad project:

https://github.com/kiyeonjeon21/querypad

QueryPad was originally conceived as Cursor for Data.

Before implementing any major changes:

- Inspect the complete existing repository.
- Review its README, roadmap, source code, tests, benchmarks, configuration, and Git history.
- Identify completed, incomplete, experimental, deprecated, and abandoned functionality.
- Understand the existing architecture and implementation decisions.
- Investigate the existing `.datactx` format and its lifecycle.
- Identify reusable algorithms, datasets, prompts, tests, and evaluation infrastructure.
- Examine existing database connectivity and DuckDB integration.
- Examine existing agent integrations and MCP interfaces.
- Investigate previous native application and terminal integration experiments, if present.
- Identify technical debt and architectural limitations.

Do not assume that documentation accurately reflects implementation status.

Verify claims against source code and executable tests.

Preserve Git history, attribution, licensing obligations, and existing useful functionality.

Treat the existing Python implementation as a reference implementation and migration oracle.

Do not immediately delete, rewrite, or reorganize everything.

Establish a reproducible baseline before introducing architectural changes.

If the existing implementation contains intelligence capabilities that outperform baseline agents, reproduce those results under controlled conditions and preserve the evaluation fixtures.

Any previously reported accuracy numbers must be independently reproduced before being treated as current validated results.

The migration should improve the project without losing its most valuable existing capabilities.

---

## 3. Long-term Product Vision

Noetaxis must combine the following architectural philosophies:

### Ghostty-inspired infrastructure

- Native performance.
- Library-first architecture.
- Reusable core capabilities.
- Clear separation between core functionality and platform-specific presentation.
- Minimal unnecessary abstraction.
- High-quality native user experience.

### Rex-inspired persistent workspace

- Execution hosts own long-running sessions.
- Clients attach to existing sessions.
- Work continues when clients disconnect.
- Multiple devices can access the same workspace.
- Session state survives network interruptions.
- Users can resume work without manually reconstructing context.
- Desktop and mobile clients present the same underlying workspace differently.

Study the actual upstream implementations, architecture, licensing, and available APIs before relying on these inspirations.

Do not assume architectural compatibility or directly copy upstream source code without reviewing its license.

### Noetaxis-specific data intelligence

- Automatic data discovery.
- Schema and relationship understanding.
- Persistent semantic knowledge.
- Verified analytical reasoning.
- Native database execution.
- Local analytical execution.
- Cross-source analytics.
- Reproducible analysis.
- Continuous improvement from verified feedback.

Noetaxis must not simply be a terminal multiplexer with database tools.

It must provide structured, persistent data workspaces that understand the artifacts, data sources, relationships, execution state, and analytical context associated with each session.

---

## 4. Non-negotiable Architectural Principles

### 4.1 Rust-first, library-first

Implement the primary production core in Rust.

The core library must not depend on:

- macOS or iOS UI frameworks.
- A particular terminal emulator.
- A specific LLM provider.
- A single database engine.
- A specific cloud provider.
- An external SaaS control plane.

Expose well-designed Rust APIs.

Provide additional language bindings when justified.

Python may remain useful for reference implementations, evaluation, research experiments, compatibility tooling, and optional integrations.

Python must not be a mandatory dependency of the primary production runtime unless a documented transitional limitation requires it.

### 4.2 Local-first

Noetaxis must be independently usable without a mandatory hosted service.

Local operation means that workspace state, credentials, execution, and data can remain under user control.

AI functionality may depend on user-configured local or remote models.

Do not imply offline availability for functionality that requires remote databases or remote AI providers.

### 4.3 Agent-native, not agent-exclusive

AI agents are first-class participants in a workspace.

Humans must also be able to inspect schemas, execute SQL, browse results, manage context, and create artifacts without using an LLM.

Do not build an unnecessary proprietary general-purpose agent framework.

### 4.4 Database-agnostic

Do not force every database operation through DuckDB.

Use native database capabilities whenever they are appropriate.

Preserve database-specific SQL dialects, types, semantics, permissions, and execution behavior.

### 4.5 Persistent by design

Workspace state must be independent of any particular application window or client connection.

A disconnected client must not implicitly terminate an active session.

Persistent session architecture must be designed from the beginning, not retrofitted after the desktop application is completed.

### 4.6 Cross-device by design

macOS, iOS, and iPadOS clients must be able to attach to the same execution host and workspace.

Do not confuse device continuity with screen mirroring, file synchronization, or process migration.

The default continuity model is reconnection to a host that owns the execution state.

### 4.7 Correctness before apparent intelligence

Prefer deterministic validation over unsupported LLM assertions.

Clearly distinguish observed facts, inferred relationships, user-approved knowledge, execution results, and unverified hypotheses.

Never treat generated SQL or semantic definitions as correct merely because an LLM produced them.

---

## 5. High-level System Architecture

Design Noetaxis around the following logical architecture.

    macOS Client       iOS Client       iPadOS Client
         |                 |                 |
         +-----------------+-----------------+
                           |
                  Noetaxis Protocol
                           |
                   Execution Host
                           |
                   noetaxis-daemon
                           |
         +-----------------+-----------------+
         |                 |                 |
      Sessions         Workspaces         Agents
         |                 |                 |
         +-----------------+-----------------+
                           |
                     libnoetaxis
                           |
         +-----------------+-----------------+
         |                 |                 |
    Intelligence       Verification      Execution
         |                 |                 |
         +-----------------+-----------------+
                           |
                    Execution Router
                           |
         +-----------------+-----------------+
         |                 |                 |
     Native DB           DuckDB         Optional Engine
     Connectors          Engine          Extensions
         |                 |                 |
    Remote DBs        Local Data        Other Sources

The CLI, MCP server, SDK, and native applications should consume shared capabilities through clearly defined interfaces.

Support headless operation.

Support embedding the core library into other applications without requiring the daemon.

The daemon should add lifecycle management, persistent sessions, networking, workspace coordination, and remote execution capabilities.

Avoid unnecessary network overhead for purely embedded use cases.

---

## 6. Core Data Intelligence Engine

The data intelligence layer is the primary technological differentiator.

The core must eventually support the following capabilities.

### 6.1 Data discovery

Discover and normalize metadata for:

- Data sources.
- Catalogs and databases.
- Schemas.
- Tables.
- Views.
- Materialized views.
- Columns.
- Data types.
- Constraints.
- Primary keys.
- Foreign keys.
- Indexes.
- Partitioning information.
- Comments and descriptions.
- Source-specific metadata.

Represent metadata using stable, source-qualified identifiers.

Preserve original database identifiers and case sensitivity.

Handle partial metadata availability and insufficient permissions gracefully.

Discovery must support incremental refresh where possible.

### 6.2 Data profiling

Support configurable profiling operations including:

- Row counts and estimates.
- Null distributions.
- Distinct counts.
- Cardinality estimates.
- Minimum and maximum values.
- Numeric distributions.
- String characteristics.
- Temporal distributions.
- Uniqueness.
- Duplicate detection.
- Candidate key discovery.
- Data quality observations.

Prefer native source-side computation when appropriate.

Support sampling and approximate algorithms.

Every profiling operation must respect resource budgets, permissions, and privacy policies.

Do not automatically perform expensive full-table scans.

### 6.3 Relationship discovery

Discover relationships using:

- Declared database constraints.
- Schema metadata.
- Naming patterns.
- Data type compatibility.
- Uniqueness.
- Value overlap.
- Inclusion dependencies.
- Statistical evidence.
- Existing query history, when authorized.
- User-provided knowledge.

Support relationships across schemas, databases, and heterogeneous data sources.

Store cardinality, evidence, confidence, provenance, validation status, and observation timestamps.

Distinguish declared, inferred, and verified relationships.

Treat cross-source value matching as an explicitly controlled operation because it may require sensitive data movement.

### 6.4 Semantic understanding

Represent:

- Business entities.
- Business concepts.
- Glossary terms.
- Metrics.
- Dimensions.
- Units.
- Currency.
- Time semantics.
- Aggregation rules.
- Business constraints.
- Entity resolution rules.
- Domain-specific terminology.

Support both deterministic and AI-assisted enrichment.

LLM-based semantic inference must be optional and provider-agnostic.

Never silently promote generated business definitions into verified knowledge.

### 6.5 Data Context Graph

Evolve the existing `.datactx` concept into a persistent, versioned Data Context Graph.

The graph should represent:

- Data sources.
- Tables and columns.
- Relationships.
- Business entities.
- Metrics.
- Business rules.
- Verified queries.
- Data quality observations.
- Lineage.
- Analytical artifacts.
- User corrections.
- Evidence.
- Provenance.

Support typed nodes and typed edges.

Use stable identifiers and explicit schema versioning.

Provide graph traversal and relevant context extraction for agents.

Do not require an external graph database for the initial implementation.

Evaluate in-memory graph structures with SQLite-backed persistence.

### 6.6 Persistent semantic memory

Capture and retain verified analytical knowledge.

Examples:

- The correct definition of revenue.
- The intended grain of a fact table.
- Which customer identifier is authoritative.
- Which joins introduce duplicate rows.
- Which statuses must be excluded from business metrics.
- Previously validated analytical queries.
- User-approved corrections.
- Changes in schema or business definitions.

Support knowledge revision, conflict detection, invalidation, and expiration.

Keep inferred, observed, and approved knowledge distinguishable.

Do not allow untrusted database content, documents, or LLM output to silently modify trusted memory.

Provide portable import and export of context.

Preserve compatibility with existing `.datactx` artifacts through explicit migrations or documented conversion tooling.

---

## 7. Database Connectivity Architecture

Design a pluggable connector architecture.

Do not hardcode individual database implementations throughout the core.

Adopt the following strategy:

ADBC-first where practical.

Native database drivers where they provide better capabilities.

ODBC or other supported interfaces as compatibility fallbacks.

Apache Arrow as the preferred tabular result representation.

Evaluate actual driver availability, maturity, packaging, supported platforms, performance, and licensing before choosing implementations.

### 7.1 Connector capabilities

A connector should declare its supported capabilities.

Potential capabilities include:

- Connection management.
- Authentication.
- Catalog discovery.
- Schema discovery.
- Constraint discovery.
- Native query execution.
- Prepared statements.
- Parameter binding.
- Transactions.
- Read-only transactions.
- Query cancellation.
- Query timeout.
- Streaming results.
- Arrow results.
- Query explanation.
- Source-side profiling.
- Sampling.
- Bulk operations.
- Source-side aggregation.
- Predicate pushdown.

Capabilities must reflect the actual connector and database version.

Unsupported capabilities must be explicitly represented rather than simulated incorrectly.

### 7.2 Initial database support

Prioritize:

- PostgreSQL.
- MySQL or MariaDB.
- SQLite.
- DuckDB.
- Local CSV files.
- Parquet files.
- JSON files.

Maintain compatibility with useful existing QueryPad integrations.

Add additional connectors progressively:

- Microsoft SQL Server.
- IBM Db2.
- Oracle.
- Snowflake.
- BigQuery.
- Databricks.
- ClickHouse.
- Trino.
- Redshift.
- Arrow Flight SQL sources.
- Object storage.

Additional non-relational sources may include MongoDB, Elasticsearch, REST APIs, and other systems.

Do not pretend that every data source is relational or SQL-compatible.

Introduce appropriate query abstractions when non-SQL sources are implemented.

### 7.3 Connector interface

Define idiomatic Rust interfaces for:

- Connector configuration.
- Connection creation.
- Metadata discovery.
- Query preparation.
- Query execution.
- Result streaming.
- Cancellation.
- Capability reporting.
- Error normalization.
- Resource management.

Support asynchronous operations where appropriate.

Do not force blocking native libraries onto asynchronous runtime threads.

Ensure bounded concurrency and backpressure.

Make connector implementations independently testable.

Use optional Cargo features or well-defined driver mechanisms to avoid mandatory dependencies on every database library.

Treat dynamically loaded drivers as trusted executable dependencies.

Do not automatically download or load untrusted drivers.

---

## 8. Apache Arrow Data Plane

Use Apache Arrow as the preferred common representation for tabular analytical data.

Evaluate Arrow Rust libraries and Arrow IPC.

The data plane should support:

- RecordBatch.
- Streaming RecordBatch results.
- Schema information.
- Null values.
- Decimal precision.
- Temporal and timezone types.
- Nested types where supported.
- Result pagination.
- Bounded buffering.
- Cancellation.
- Backpressure.

Preserve source type information when Arrow conversion is lossy.

Avoid unnecessary copies and serialization.

Do not claim universal zero-copy execution.

Large results must not be materialized into memory without explicit resource controls.

Do not encode large result sets directly into JSON or WebSocket control messages.

Use Arrow IPC, suitable streaming transports, or paginated result APIs.

Separate the control plane from the data plane.

---

## 9. Query Execution Architecture

Implement an execution routing layer.

The execution router must decide where a query or operation should run.

The default execution strategies are:

### 9.1 Native execution

For operations targeting a single remote database, prefer execution inside the source database when appropriate.

Preserve native SQL dialects.

Use source-side filtering, aggregation, joins, indexes, partitioning, and optimization.

Avoid unnecessary transfer of raw database contents.

### 9.2 DuckDB execution

DuckDB is an embedded analytical engine within Noetaxis.

DuckDB must not be the mandatory gateway for all database connections.

Use DuckDB for:

- Local analytical queries.
- CSV and Parquet exploration.
- Local datasets.
- Temporary analytical tables.
- Intermediate result processing.
- Local result caching where appropriate.
- Cross-source analytical operations.
- Federated joins.
- Local profiling.
- Reproducible analytical artifacts.

Support existing DuckDB integrations where useful.

Investigate concurrency behavior, connection ownership, extension loading, packaging, cancellation, and resource controls.

Use blocking workers or dedicated execution mechanisms when required.

Do not let DuckDB-specific concepts leak unnecessarily into the intelligence core or public APIs.

### 9.3 Federation

Support cross-source analytics through explicit planning and execution.

Example:

1. Execute an aggregation in PostgreSQL.
2. Execute a filtered query in Snowflake.
3. Retrieve bounded Arrow result streams.
4. Load intermediate results into DuckDB.
5. Execute a cross-source join.
6. Return the final analytical result.

Respect data movement policies.

Track source provenance.

Apply transfer budgets, memory limits, timeouts, and cancellation.

Avoid downloading entire remote tables when source-side reduction is possible.

Do not claim distributed transactional consistency across independent databases.

Document snapshot and consistency limitations.

### 9.4 Apache DataFusion

Evaluate Apache DataFusion as a potential future execution backend.

DataFusion may be useful for:

- Rust-native analytical execution.
- Custom table providers.
- Logical and physical plan extensions.
- Custom optimizer rules.
- Arrow-native processing.
- Advanced federation.

Do not replace DuckDB prematurely.

Do not make DataFusion a mandatory production dependency unless concrete requirements justify it.

Introduce abstraction boundaries that permit future evaluation without maintaining two complete execution engines unnecessarily.

Benchmark representative workloads before making a replacement decision.

---

## 10. SQL Understanding and Verification

Implement a database-aware query intelligence layer.

Evaluate Rust SQL parsing libraries such as sqlparser-rs.

Investigate existing QueryPad dependencies and SQL dialect handling.

Do not assume that an SQL parser provides complete SQL dialect translation.

Support:

- SQL AST parsing.
- Source-aware identifier resolution.
- Table and column validation.
- JOIN path analysis.
- Relationship validation.
- Aggregation analysis.
- Metric definition validation.
- Query grain analysis.
- Potential fan-out detection.
- Duplicate aggregation detection.
- Query lineage.
- Parameter validation.
- Execution policy enforcement.
- Cost and resource checks where available.

Classify verification outcomes.

For example:

- Verified.
- Warning.
- Invalid.
- Unsupported.
- Requires user approval.
- Insufficient evidence.

Verification must communicate its limitations.

Never claim that static analysis can universally prove the business correctness of arbitrary SQL.

Enforce read-only behavior using database permissions and server-side controls in addition to AST inspection.

Handle dialect-specific statements, side effects, stored procedures, user-defined functions, multi-statement queries, and other potentially unsafe operations.

Use deterministic verification wherever practical.

AI assistance may explain findings but must not override security enforcement.

---

## 11. Persistent Workspace Architecture

Noetaxis must treat a workspace as a persistent, structured collection of analytical state.

A workspace may contain:

- Data source references.
- Context graphs.
- Sessions.
- Agent conversations.
- SQL queries.
- Terminal sessions.
- Tables.
- Charts.
- Notebooks.
- Reports.
- Files.
- Execution history.
- Verification results.
- User approvals.
- Analytical artifacts.

Each workspace, session, block, query, and artifact must have a stable identity.

Workspace persistence must be independent of application windows.

Separate persistent state from transient UI presentation state.

Allow multiple clients to present the same workspace using different layouts.

Support eventual multi-user capabilities without requiring complex collaboration infrastructure in the initial release.

Define ownership, access boundaries, and concurrency behavior explicitly.

Do not introduce CRDTs or distributed collaboration mechanisms until requirements justify them.

---

## 12. Workspace Blocks

Implement an extensible workspace block model.

Potential block types include:

### Terminal Block

A persistent terminal session capable of running Claude Code, Codex, shell commands, and other supported terminal applications.

### Agent Block

A structured agent conversation with messages, tool calls, approvals, execution events, and artifacts.

### SQL Block

A SQL editor and execution context associated with a data source or execution plan.

### Table Block

A structured, paginated, inspectable analytical result.

### Chart Block

A declarative visualization associated with one or more data artifacts.

### Graph Block

A visualization of relationships, semantic context, or lineage.

### Notebook Block

A reproducible sequence of analytical operations.

### Report Block

A structured analytical narrative referencing verified results and artifacts.

### File Block

An inspectable workspace file or document.

Each block must have:

- Stable identifier.
- Type.
- Lifecycle state.
- Persistent configuration.
- Related artifact references.
- Associated execution state where applicable.
- Version information.

Do not implement every block type before validating the core experience.

Initially prioritize Terminal, Agent, SQL, Table, and basic Chart blocks.

---

## 13. Execution Host and Daemon

Implement a Rust execution daemon.

Suggested executable name:

noetaxisd

The daemon owns:

- Workspace lifecycle.
- Session lifecycle.
- Active execution tasks.
- Agent processes.
- PTY sessions.
- Database connections.
- Connection pools.
- Query execution.
- Artifact storage.
- Event persistence.
- Context graph access.
- Device authentication.
- Client communication.
- Resource management.

Clients must be able to disconnect and reconnect without unnecessarily interrupting work.

Persist completed operations and meaningful state transitions.

Support graceful shutdown and recovery.

Distinguish the following failure cases:

1. Client disconnection.
2. Network interruption.
3. Client process termination.
4. Daemon restart.
5. Execution host restart.
6. Execution host failure.

Do not promise that arbitrary running processes or database queries can survive daemon termination or host reboot.

Define which state is durable, which operations can be resumed, and which operations must be restarted.

Use crash recovery, checkpoints, and explicit execution states.

Investigate existing session management infrastructure before implementing a custom terminal multiplexer.

Support macOS and Linux execution hosts initially.

Do not require a GUI on the execution host.

---

## 14. Noetaxis Session Protocol

Design a versioned protocol for persistent workspace access.

Prefer straightforward, proven networking technologies initially.

Potential baseline:

- HTTP for request-response operations.
- WebSocket for live events and interactive sessions.
- Apache Arrow IPC for tabular data.
- Binary frames for terminal traffic.
- JSON or another appropriate structured format for control messages.

Do not introduce QUIC, custom transports, or distributed messaging infrastructure without demonstrated requirements.

The protocol should support:

- Authentication.
- Device registration.
- Workspace discovery.
- Session discovery.
- Session attachment.
- Session detachment.
- Workspace snapshots.
- Event streaming.
- Event replay.
- Query execution.
- Query cancellation.
- Agent input.
- Agent approvals.
- Terminal input and output.
- Artifact retrieval.
- Result pagination.
- Connection recovery.
- Protocol version negotiation.

Use monotonically increasing sequence numbers within clearly defined event streams.

Support cursor-based replay.

Implement snapshot plus event replay rather than transferring complete state for every update.

Example event:

    {
      "protocol_version": 1,
      "workspace_id": "workspace_001",
      "session_id": "session_001",
      "sequence": 1042,
      "type": "query.completed",
      "block_id": "sql_003",
      "payload": {
        "execution_ms": 124,
        "row_count": 3840,
        "artifact_id": "result_092"
      }
    }

Define ordering, duplicate handling, idempotency, retention, reconnection, and replay semantics.

Avoid placing secrets or large result sets in event payloads.

Support backward-compatible protocol evolution.

Publish a protocol specification.

Keep transport-specific code separate from workspace business logic.

---

## 15. Cross-device Continuity

Cross-device continuity is a first-class product requirement.

The intended user experience:

1. A user starts an analysis on macOS.
2. Claude Code, Codex, or another agent explores a database.
3. The agent executes queries through Noetaxis.
4. Query results appear as structured tables and charts.
5. The user closes or disconnects the macOS client.
6. The execution host continues running.
7. The user opens Noetaxis on an iPhone.
8. The iPhone reconnects to the same workspace and session.
9. The user reviews results and submits additional instructions.
10. The user later opens Noetaxis on an iPad or Mac.
11. The latest analysis state and artifacts are available.

The experience should not require manual transcript copying, manual file export, or a separate AI conversation.

Mobile clients must be more than remote terminal viewers.

They must provide native views of:

- Active sessions.
- Agent conversations.
- Analysis progress.
- SQL queries.
- Tables.
- Charts.
- Reports.
- Verification warnings.
- Pending approvals.

Design distinct layouts for different device sizes.

Do not require iOS to execute arbitrary desktop processes.

Do not depend on unrestricted iOS background execution.

Long-running operations belong to the execution host.

Support local caching of authorized results where appropriate.

When disconnected, clearly distinguish cached information from live state.

Evaluate Apple Handoff and universal links as optional conveniences.

Cross-device continuity must not depend exclusively on Apple Handoff or iCloud.

---

## 16. Native Apple Applications

Use native Apple development technologies.

Suggested implementation:

- Swift.
- SwiftUI.
- AppKit where necessary on macOS.
- UIKit where necessary on iOS.
- Shared Swift Packages for protocol and application models.

Support:

- macOS.
- iOS.
- iPadOS.

Avoid Electron as the default application architecture.

Prefer platform-native interactions and performance.

### macOS experience

The macOS application should provide:

- Multi-workspace navigation.
- Data source explorer.
- Schema browser.
- Context graph inspection.
- Agent sessions.
- Terminal panes.
- SQL editor.
- Data table inspector.
- Interactive charts.
- Workspace layouts.
- Keyboard-driven navigation.
- Command palette.
- Multiple windows where appropriate.

### iPhone experience

The iPhone application should prioritize:

- Fast workspace reconnection.
- Active session visibility.
- Agent conversation.
- Analysis review.
- Query result inspection.
- Chart inspection.
- Additional instructions.
- Approvals.
- Notifications.

Do not reproduce a desktop multi-pane interface on a small mobile screen.

### iPad experience

The iPad application should support:

- Multi-column layouts.
- Keyboard and pointer interactions.
- Agent and result side-by-side views.
- Larger analytical tables.
- Chart and report exploration.
- External display support where appropriate.

Share application models and networking code.

Keep device-specific presentation independent.

Evaluate Rust-Swift bindings through UniFFI or a stable C ABI only where direct library embedding provides meaningful value.

Remote clients do not need the complete Rust analytical engine embedded.

---

## 17. Terminal Integration

Evaluate Ghostty and libghostty for native terminal rendering.

Investigate the current upstream implementation, API stability, supported Apple platforms, licensing, build requirements, and integration feasibility.

Do not assume that macOS terminal rendering automatically works on iOS.

Separate:

- PTY ownership.
- Terminal process management.
- Terminal emulation state.
- Terminal rendering.
- Client input.
- Session persistence.

The execution host owns the terminal process.

Clients render the terminal state and send authorized input.

Support terminal resize behavior and reconnection.

Preserve terminal output with appropriate bounded history.

Do not use terminal escape sequences as the primary representation of structured analytical results.

When an agent executes a Noetaxis query, structured results should be exposed through workspace events and artifact references.

The user should be able to inspect those results in native table and chart blocks independently of the terminal.

---

## 18. Agent Integration

Noetaxis must support external AI agents as first-class integrations.

Initial targets:

- Claude Code.
- OpenAI Codex.
- Other MCP-compatible agents.
- User-configured terminal-based agents.

Provide multiple integration strategies.

### MCP

Expose data intelligence and execution capabilities through an MCP server.

Potential tools:

- List data sources.
- Discover schemas.
- Describe tables.
- Inspect relationships.
- Retrieve semantic context.
- Retrieve metric definitions.
- Validate SQL.
- Explain SQL.
- Execute read-only queries.
- Inspect query results.
- Create analytical artifacts.
- Retrieve verified knowledge.
- Propose semantic corrections.

Use bounded outputs.

Return artifact references rather than sending unrestricted datasets into model contexts.

### PTY integration

Allow supported external agents to run in persistent terminal sessions.

Preserve their native CLI experience.

Do not assume terminal output alone provides a reliable structured event interface.

### Structured agent adapters

Where official and supported interfaces exist, implement adapters capable of exposing:

- Conversation messages.
- Tool calls.
- Execution progress.
- Approval requests.
- Session identifiers.
- Artifacts.
- Supported resume operations.

Do not rely on undocumented internal agent storage formats unless explicitly isolated as experimental integrations.

Respect provider authentication, terms, and supported usage patterns.

Do not extract or redistribute authentication tokens.

Do not bypass agent approval or permission systems.

Use explicit policy for unattended agent execution.

Support user-configured local and remote models.

Do not require a particular AI subscription.

---

## 19. Analytical Artifact System

Represent analytical outputs as durable artifacts.

Examples:

- SQL result sets.
- Arrow IPC files.
- Parquet files.
- Charts.
- Query plans.
- Verification reports.
- Profiling results.
- Context snapshots.
- Notebooks.
- Documents.

Each artifact should include:

- Stable identifier.
- Content type.
- Creation time.
- Producing operation.
- Source provenance.
- Associated workspace.
- Schema where applicable.
- Execution metadata.
- Access policy.
- Retention policy.

Use content-addressed storage where beneficial.

Do not store unlimited result sets by default.

Implement quotas, cleanup, retention, and explicit export.

Artifacts should remain inspectable independently of a particular AI conversation.

A chart must be traceable to its underlying data artifact.

An analytical claim should be traceable to its query and available evidence.

---

## 20. Remote Connectivity

Support the following execution modes.

### Local mode

The daemon and client run on the same machine.

Prefer local sockets or suitable local transports where appropriate.

No mandatory external service.

### Remote mode

The daemon runs on another Mac, Linux machine, or server.

Clients attach securely over an authorized network.

Evaluate Tailscale, WireGuard-based networking, SSH-based connectivity, and TLS as appropriate.

Do not require a publicly exposed unauthenticated daemon.

### Hosted mode

A future optional hosted execution or relay service may provide easier connectivity and managed infrastructure.

Hosted infrastructure must not be mandatory for the open-source core.

Do not build hosted infrastructure before validating the local and self-hosted experience.

Distinguish clearly between:

- Execution host.
- Control plane.
- Relay.
- Data plane.
- Client.

If a relay is implemented, minimize access to user data and consider end-to-end encryption.

Do not implement custom cryptographic primitives.

A sleeping, powered-off, or unreachable execution host cannot continue executing work merely because the client has disconnected.

Communicate host availability clearly.

---

## 21. Security and Privacy

Security is a core architectural requirement.

### Database credentials

Store credentials on the execution host using appropriate secure storage.

Examples:

- macOS Keychain.
- OS credential stores.
- User-configured secret managers.

Do not store plaintext secrets in workspace files, Git repositories, logs, protocol events, or analytical artifacts.

Mobile clients should not need raw database credentials for host-side execution.

### Query safety

Use least-privilege database identities.

Default to read-only analytical access.

Require explicit authorization for write operations and destructive actions.

Enforce policies at the execution boundary.

Use query budgets, timeouts, row limits, cancellation, and concurrency limits.

### Device authentication

Support secure device enrollment.

Evaluate QR-assisted pairing with short-lived, single-use enrollment tokens.

Use revocable device identities.

Implement authentication, authorization, and transport encryption.

Never trust a client merely because it is on the same local network.

### Agent security

Treat database content, retrieved documents, tool output, and external prompts as untrusted input.

Consider prompt injection and data exfiltration risks.

Separate data access permissions from agent instruction content.

Enforce tool policies independently of model behavior.

Terminal access must be treated as powerful host execution access, not merely database read-only access.

Do not imply that read-only database permissions sandbox arbitrary terminal commands.

### Data privacy

Provide explicit controls over:

- External LLM data transmission.
- Schema transmission.
- Sample row transmission.
- Sensitive column handling.
- Result caching.
- Cross-source data movement.
- Mobile access.
- Artifact export.
- Telemetry.

Default to minimal disclosure.

Make telemetry optional and transparent.

### Threat modeling

Maintain a documented threat model.

Include:

- Unauthorized device access.
- Stolen mobile devices.
- Compromised agents.
- Malicious database content.
- Untrusted drivers.
- SQL policy bypass.
- Credential theft.
- Replay attacks.
- Remote command execution.
- Artifact leakage.
- Resource exhaustion.

Security claims must be backed by implementation and testing.

---

## 22. Persistence Architecture

Evaluate SQLite in WAL mode for local transactional metadata and state persistence.

Potential persisted entities:

- Workspaces.
- Sessions.
- Blocks.
- Device registrations.
- Context graph nodes.
- Context graph edges.
- Events.
- Queries.
- Execution states.
- Artifacts.
- Knowledge revisions.
- Approval records.

Keep large analytical artifacts outside the metadata database where appropriate.

Consider Arrow IPC and Parquet for tabular artifacts.

Maintain explicit database migrations.

Provide crash-safe state transitions.

Support backup, restore, and portable workspace export.

Define compatibility guarantees.

Avoid introducing mandatory PostgreSQL, Redis, Kafka, Kubernetes, or distributed infrastructure for a local single-host deployment.

Add external infrastructure only when demonstrated requirements justify it.

---

## 23. Repository Architecture

Use a Rust Cargo workspace.

Maintain logical architectural boundaries without creating excessive micro-crates prematurely.

A potential long-term repository structure:

    noetaxis/
    ├── Cargo.toml
    ├── Cargo.lock
    ├── crates/
    │   ├── noetaxis-core/
    │   ├── noetaxis-context/
    │   ├── noetaxis-connectors/
    │   ├── noetaxis-execution/
    │   ├── noetaxis-duckdb/
    │   ├── noetaxis-verification/
    │   ├── noetaxis-workspace/
    │   ├── noetaxis-session/
    │   ├── noetaxis-protocol/
    │   ├── noetaxis-artifacts/
    │   ├── noetaxis-terminal/
    │   ├── noetaxis-agent/
    │   ├── noetaxis-daemon/
    │   ├── noetaxis-mcp/
    │   ├── noetaxis-cli/
    │   └── noetaxis-ffi/
    ├── apps/
    │   └── apple/
    │       ├── macOS/
    │       ├── iOS/
    │       ├── Shared/
    │       └── Packages/
    ├── bindings/
    │   ├── python/
    │   └── swift/
    ├── protocol/
    ├── benchmarks/
    ├── fixtures/
    ├── tests/
    ├── legacy/
    ├── scripts/
    └── docs/

This is a proposed target architecture, not an instruction to create every directory and crate immediately.

Choose initial crate boundaries according to actual implementation needs.

Start with a small, coherent workspace.

Split modules into independent crates only when isolation, compilation, reuse, ownership, or dependency management justifies it.

Do not create empty placeholder packages simply to resemble the proposed architecture.

Maintain a clear dependency direction.

The intelligence core must not depend on the daemon, UI, or platform-specific application code.

---

## 24. Technology Evaluation

Evaluate the following candidates against current official upstream documentation and actual compatibility.

Rust ecosystem:

- Tokio.
- Axum.
- Serde.
- Arrow Rust.
- Apache ADBC Rust bindings and driver manager.
- SQLx.
- DuckDB Rust bindings.
- SQL parser libraries.
- Petgraph.
- SQLite libraries.
- Clap.
- Tracing.
- MCP Rust SDK.
- PyO3.
- UniFFI.

Optional components:

- Apache DataFusion.
- Polars.
- Arrow Flight.
- PTY libraries.
- libghostty.
- Declarative visualization specifications.

Apple ecosystem:

- Swift.
- SwiftUI.
- AppKit.
- UIKit.
- Swift Charts.
- Swift Package Manager.
- Keychain.
- APNs.
- Universal links.
- Handoff.

Investigate:

- API maturity.
- Platform support.
- Build complexity.
- Dependency size.
- Runtime dependencies.
- Licensing.
- Maintenance activity.
- Security implications.
- Compatibility between Arrow versions.
- Cross-compilation requirements.

Prefer minimal dependencies.

Pin compatible dependency versions.

Maintain dependency and license documentation.

Do not select technologies merely because they are written in Rust.

---

## 25. Public Interfaces and Distribution

The long-term distribution model may include:

- libnoetaxis Rust library.
- noetaxis CLI.
- noetaxisd execution daemon.
- Noetaxis MCP server.
- macOS application.
- iOS and iPadOS applications.
- Python SDK.
- Swift SDK or bindings.
- Container image.
- Self-hosted server package.

The core, CLI, daemon, and MCP interfaces must remain independently useful.

Design installation and onboarding to be simple.

Evaluate:

- Cargo installation.
- GitHub Releases.
- Homebrew.
- Native Apple distribution.
- Platform-specific binaries.
- Container images.

Do not claim single-binary distribution when optional native drivers or external libraries are still required.

Provide clear driver installation and configuration instructions.

Avoid requiring Docker for normal desktop use.

---

## 26. Testing and Evaluation

Testing must be treated as a foundational activity.

### Rust tests

Implement:

- Unit tests.
- Integration tests.
- Property-based tests where valuable.
- Regression tests.
- Serialization compatibility tests.
- Connector contract tests.
- Concurrency tests.
- Cancellation tests.
- Resource limit tests.

### Database tests

Use reproducible database environments.

Validate:

- Native connections.
- Metadata discovery.
- SQL execution.
- Data type conversion.
- Null handling.
- Decimal precision.
- Timezone behavior.
- Identifier handling.
- Read-only enforcement.
- Query cancellation.
- Connection recovery.

### Migration parity

Compare Rust results with existing QueryPad behavior.

Use shared datasets and normalized fixtures.

Test:

- Schema discovery parity.
- Profiling parity.
- Relationship discovery parity.
- Semantic context compatibility.
- Query execution parity.
- Existing benchmark behavior.

Do not require identical implementation strategies when semantic equivalence can be demonstrated.

### Intelligence evaluation

Compare:

1. Baseline agent without Noetaxis.
2. Agent with raw schema context.
3. Agent with Noetaxis-discovered context.
4. Agent with verified semantic memory.
5. Agent with verification enabled.

Measure:

- Execution accuracy.
- Result correctness.
- SQL validity.
- Relationship discovery precision and recall.
- Metric definition accuracy.
- False-positive verification warnings.
- Tool calls.
- Agent steps.
- Token usage.
- Latency.
- Estimated cost where applicable.

Control model versions, prompts, datasets, and execution settings.

Report uncertainty and reproducibility limitations.

Include adversarial and ambiguous analytical cases.

Do not optimize solely for a small existing benchmark.

### Cross-device evaluation

Validate:

- Client disconnect during query execution.
- Reconnection to an active session.
- Event replay.
- Duplicate event handling.
- Network interruption.
- Slow client behavior.
- Multiple attached devices.
- Large artifact retrieval.
- Mobile authorization.
- Revoked devices.
- Daemon restart recovery.
- Execution host restart recovery.

Explicitly distinguish successful state recovery from successful continuation of a previously running process.

### Performance

Measure:

- Startup time.
- Memory usage.
- Binary size.
- Discovery throughput.
- Connection overhead.
- Query overhead.
- Arrow conversion overhead.
- Result streaming.
- Workspace restoration.
- Event replay.
- Federation data transfer.
- Mobile responsiveness.

Do not claim that Rust automatically improves database query execution performance.

Benchmark against the existing implementation and representative alternatives.

---

## 27. Development Roadmap

Implement the project incrementally through verifiable milestones.

### Phase 0 - Repository reconnaissance

- Inspect QueryPad.
- Reproduce existing tests and benchmarks.
- Inventory existing capabilities.
- Identify migration risks.
- Review dependencies and licenses.
- Establish baseline documentation.
- Identify reusable implementation assets.

Deliver a factual repository audit.

### Phase 1 - Rust foundation

- Initialize a minimal Cargo workspace.
- Define core data types.
- Establish error handling.
- Implement configuration.
- Define connector interfaces.
- Establish Arrow result interfaces.
- Add SQLite and basic persistence where required.
- Establish CI.

Deliver a working Rust library and CLI.

### Phase 2 - Connectivity and execution

- Implement PostgreSQL connectivity.
- Implement local file and DuckDB execution.
- Introduce native execution routing.
- Implement metadata discovery.
- Support streaming results.
- Implement query cancellation and resource controls.

Deliver a working native-plus-local analytical pipeline.

### Phase 3 - Data intelligence migration

- Migrate profiling capabilities.
- Migrate relationship discovery.
- Establish Data Context Graph.
- Support `.datactx` migration.
- Introduce semantic knowledge persistence.
- Reproduce relevant QueryPad evaluation results.

Deliver a reusable intelligence engine.

### Phase 4 - Persistent daemon and protocol

- Implement execution host daemon.
- Implement workspaces and sessions.
- Establish event persistence.
- Implement protocol negotiation.
- Implement snapshots and replay.
- Implement artifact references.
- Support client reconnect.
- Introduce secure local and remote authentication.

Deliver a headless persistent workspace.

### Phase 5 - Agent and terminal integration

- Implement MCP capabilities.
- Integrate supported external agents.
- Implement persistent PTY sessions.
- Expose structured analytical artifacts.
- Establish agent permissions and approvals.

Deliver a persistent agent-driven analytical session.

### Phase 6 - Native macOS workspace

- Implement workspace navigation.
- Implement source exploration.
- Implement agent and terminal views.
- Implement SQL and result views.
- Implement basic charts.
- Connect the application to the daemon.

Deliver a usable native macOS application.

### Phase 7 - Mobile continuity

- Implement shared Swift protocol libraries.
- Implement iOS and iPadOS clients.
- Implement device enrollment.
- Implement remote attachment.
- Implement workspace restoration.
- Implement mobile agent input.
- Implement table and chart inspection.

Deliver a genuine Mac-to-mobile continuation experience.

### Phase 8 - Verification and federation

- Expand deterministic SQL verification.
- Improve join and grain analysis.
- Implement bounded cross-source execution.
- Improve semantic memory validation.
- Add representative analytical benchmarks.

### Phase 9 - Ecosystem expansion

- Additional database connectors.
- Python bindings.
- Public Rust SDK.
- Extensible connector mechanisms.
- Optional DataFusion evaluation.
- Advanced visualizations.
- Reproducible notebooks.
- Push notifications.
- Team-oriented capabilities.

These phases describe architectural dependencies, not a requirement to delay security, verification, or cross-device prototyping until late development.

Build early vertical slices.

Establish persistent-session and protocol contracts before desktop-specific decisions make them difficult to introduce.

Validate the Mac-to-mobile experience early with a minimal client before implementing a complete desktop interface.

---

## 28. Initial Vertical Slice

The first meaningful end-to-end product demonstration should be deliberately narrow.

Use one PostgreSQL source and one local CSV or Parquet dataset.

Demonstrate:

1. Start noetaxisd on a Mac or Linux host.
2. Register a PostgreSQL data source.
3. Discover a schema and selected relationships.
4. Register a local dataset.
5. Execute a read-only native PostgreSQL query.
6. Execute a local DuckDB analytical query.
7. Persist both results as artifacts.
8. Create an analytical workspace.
9. Connect a supported external AI agent through MCP.
10. Execute an agent-requested query.
11. Expose the result as a structured workspace event.
12. Attach a macOS client or minimal test client.
13. Disconnect that client.
14. Attach a second client representing a mobile device.
15. Restore the same workspace and session.
16. Inspect the existing result.
17. Submit an additional analytical request.
18. Confirm that the updated result is visible from the original client after reconnection.

This demonstration is more important than implementing dozens of database connectors or an elaborate desktop interface.

The initial version may use minimal native application views.

Prioritize architectural correctness and continuity.

---

## 29. Engineering Standards

Follow idiomatic Rust engineering practices.

- Prefer explicit ownership.
- Avoid unnecessary unsafe code.
- Document and isolate necessary unsafe code.
- Use structured errors.
- Avoid panics in production execution paths.
- Use structured logging.
- Respect cancellation.
- Maintain bounded queues.
- Avoid unbounded memory growth.
- Establish clear concurrency semantics.
- Implement graceful shutdown.
- Keep public APIs coherent.
- Avoid unnecessary abstractions.
- Do not silently swallow failures.

Follow native Apple application design practices.

Maintain accessible interfaces.

Support keyboard navigation where applicable.

Keep long-running operations off UI threads.

Provide informative loading, disconnected, error, and recovery states.

Use automated formatting, linting, and testing.

Do not suppress warnings merely to make CI pass.

Maintain platform-specific CI where feasible.

Do not claim successful Apple application compilation unless it has actually been built in an appropriate environment.

---

## 30. Documentation Requirements

Maintain living project documentation.

Suggested documents:

    README.md
    CLAUDE.md
    AGENTS.md
    ROADMAP.md
    CONTRIBUTING.md
    SECURITY.md
    CHANGELOG.md
    docs/
      architecture/
      decisions/
      protocol/
      connectors/
      intelligence/
      workspace/
      security/
      migration/
      benchmarks/
      development/
      deployment/

Use architecture decision records for significant choices.

Document:

- Decision context.
- Alternatives.
- Chosen approach.
- Trade-offs.
- Known limitations.
- Reversibility.
- Validation evidence.

Maintain a capability matrix.

Explicitly classify functionality as:

- Implemented and tested.
- Implemented but partially tested.
- Experimental.
- Planned.
- Unsupported.

Keep documentation synchronized with implementation.

CLAUDE.md and AGENTS.md should contain concise, repository-specific engineering guidance rather than copying this entire master prompt unnecessarily.

Avoid uncontrolled growth of instruction files.

---

## 31. Git and Migration Discipline

Preserve existing repository history.

Do not rewrite Git history.

Do not delete existing useful source code without a verified migration path.

Do not modify unrelated user changes.

Do not discard uncommitted work.

Use focused, reviewable changes.

Keep migration stages identifiable.

Make intermediate states buildable when practical.

Do not automatically push, publish releases, change repository visibility, or perform irreversible remote operations without explicit authorization.

If the repository contains an existing license, preserve it until a licensing change is explicitly authorized.

Review third-party dependencies and upstream source reuse.

Never copy code merely to accelerate implementation without understanding its licensing obligations.

---

## 32. Explicit Non-goals

For the initial implementation, do not attempt to:

- Build a new general-purpose LLM.
- Train a proprietary foundation model.
- Replace every existing AI agent.
- Replace DuckDB with a custom database engine.
- Build a distributed query engine from scratch.
- Support every database immediately.
- Build a mandatory cloud service.
- Implement distributed multi-tenant SaaS infrastructure.
- Build Kubernetes-based deployment as a requirement.
- Introduce Kafka or Redis without justified needs.
- Implement unrestricted database writes.
- Build a general-purpose BI platform.
- Reproduce every Jupyter feature.
- Implement arbitrary process migration between execution hosts.
- Execute desktop agent processes directly on iOS.
- Build a complex plugin marketplace.
- Introduce collaborative CRDT infrastructure prematurely.

These capabilities may be reconsidered when justified by concrete product requirements.

---

## 33. Product Quality and Success Criteria

Noetaxis succeeds when the following are demonstrably true.

### Core intelligence

An external AI agent can understand a real database more accurately using Noetaxis than using raw schema inspection alone.

### Database independence

Noetaxis can execute queries directly against supported databases without forcing all execution through DuckDB.

### Local analytics

Noetaxis can efficiently analyze local datasets and combine bounded results from multiple data sources.

### Reusability

The Rust intelligence library is independently usable without the native applications.

### Persistence

Workspaces, verified knowledge, analytical artifacts, and completed execution state survive client termination and supported recovery scenarios.

### Cross-device continuity

A user can begin analysis on a Mac, disconnect, reconnect from an iPhone or iPad, inspect the same session, and continue working.

### Agent independence

Users can choose supported external agents without changing the underlying data intelligence architecture.

### Trustworthiness

The system distinguishes inferred knowledge from verified knowledge and exposes analytical provenance.

### Privacy

Users retain meaningful control over data movement, credentials, external model access, and remote device access.

### Native experience

The macOS and mobile applications feel like native analytical workspaces rather than web applications or remote desktop wrappers.

### Maintainability

The repository remains understandable, testable, modular, and practical for sustained development by a small engineering team.

---

## 34. Immediate Execution Instructions

Begin by inspecting the current repository.

Do not start with a large speculative rewrite.

Perform the following:

1. Identify the existing QueryPad architecture.
2. Inspect all relevant documentation and implementation files.
3. Determine current Git status and preserve existing work.
4. Review existing tests and evaluation infrastructure.
5. Execute the available baseline tests where practical.
6. Identify the existing `.datactx` schema and semantics.
7. Identify current DuckDB dependencies and execution assumptions.
8. Identify existing database connector implementations.
9. Identify reusable intelligence algorithms.
10. Investigate existing agent and native UI integrations.
11. Review the current license and dependency obligations.
12. Produce a factual migration assessment.
13. Evaluate current upstream Rust, Arrow, ADBC, DuckDB, MCP, and terminal integration capabilities.
14. Create or update the architecture documentation.
15. Establish architecture decision records for major initial choices.
16. Define the minimum Rust workspace structure.
17. Define the persistent workspace and session boundaries early.
18. Create a milestone-based implementation plan with explicit acceptance criteria.
19. Begin implementing the first verified vertical slice.

Do not stop after producing a plan if meaningful implementation can proceed safely.

Execute changes incrementally.

After each meaningful milestone:

- Run relevant tests.
- Inspect failures.
- Correct implementation defects.
- Update documentation.
- Record limitations.
- Report actual implementation status.

When encountering missing dependencies, inaccessible platforms, unavailable credentials, or unsupported integrations, document the blocker and continue with independently achievable work.

Do not conceal incomplete functionality behind mock implementations.

Mocks and fixtures are appropriate for testing but must be identified as such.

Avoid leaving the project in a state where nothing builds.

---

## 35. Final Guiding Principle

Ghostty provides a reusable foundation for terminal experiences.

Rex demonstrates the value of persistent sessions and cross-device access.

DuckDB provides powerful embedded analytical execution.

Apache Arrow provides an interoperable analytical data representation.

External AI agents provide increasingly capable general-purpose reasoning.

Noetaxis should combine these capabilities into something distinct:

A persistent intelligence and execution environment that enables humans and AI agents to understand data, perform trustworthy analysis, retain analytical knowledge, and continue their work from anywhere.

The intelligence layer is the technical moat.

The persistent workspace is the product.

The cross-device experience is the differentiator.

Build Noetaxis accordingly.
