# ADR 0030: Protocol read operations for discovery

Status: Accepted (2026-12-18)

## Context

The Phase 5 milestone that adds the MCP server offers an external agent read-only discovery tools: list sources, describe the schema and a table, inspect relationships, read the semantic model and its metric definitions, resolve a business term, validate SQL without running it, and retrieve verified knowledge.
[ADR 0027](0027-phase-5-crate-boundary.md) puts the MCP server in the CLI and lets it reach the daemon only through `noetaxis-protocol` and its client, never through the daemon's internals, a source or a graph file.
So every answer those tools give has to be an operation of the session protocol.

Version 1 of the protocol ([v1.md](../protocol/v1.md)) already lists the sources of a workspace and shows a source with the tables and relationships of its latest recorded discovery (`ShowSourceResponse`).
It has no operation for the columns of a table, the semantic model, term resolution, statement validation or the items a user approved.
The daemon already records all of it: discovery writes each source's graph file with its column nodes (declared type, nullability, ordinal), its relationships with their provenance, the semantic model's entity, dimension and measure nodes, and every decision ([ADR 0013](0013-data-context-graph-model-and-storage.md), [ADR 0022](0022-workspace-graph-location.md)).
`noetaxis-core` already rebuilds the semantic model from a graph view (`GraphView::semantic_model`), builds and ranks the term catalog (`build_term_catalog`, `resolve_terms`), routes a statement (`route`) and checks it read-only before execution (`Connection::check_statement`).
The graph view already carries each node's status and, for a decided relationship, its latest decision, so no new accessor of the core is needed.

[ADR 0014](0014-knowledge-status-and-revision-semantics.md) and [ADR 0015](0015-datactx-import-and-portable-graph-export.md) make a decision the only writer of status `approved`, and the milestone's verified knowledge must answer only `declared` and `approved` items.

## Alternatives

- **Protocol version 2.**
  A new version would let the read operations change existing types, but nothing existing needs to change, and a second version would make the daemon serve two documents and every client negotiate again.
  Rejected: the compatibility rules of [the protocol index](../protocol/README.md) make a new path, a new field and a new error code compatible inside a version.
- **Extending `ShowSourceResponse` with the columns, the model and the knowledge.**
  One more optional field per part would be compatible too, but every show of a source would read and send the whole graph, and term resolution and statement validation take a request body that a `GET` of a source has no place for.
  Rejected.
- **Workspace-scoped paths, such as `/v1/workspaces/{workspace_id}/sources/{source_id}/schema`.**
  They would let the daemon refuse a source of another workspace by its path.
  Rejected: every existing source path of version 1 is by source ID alone (`/v1/sources/{source_id}`, `/remove`, `/discover`), a source ID names its workspace for its whole life (`Source.workspace_id`), and the protocol has no per-workspace authorization today, so a workspace in the path would check nothing a client cannot check from the source it lists.
  A client bound to one workspace, as the MCP server is, checks that a source it is asked about is one of its workspace's sources before it calls these operations.
- **The MCP server reading the graph file or opening the source itself.**
  Rejected by ADR 0027: the MCP server reaches the daemon only through the protocol.

## Choice

Version 1 gains five read operations, each by source ID, served by `noetaxisd` through the routes both listeners share, so the local listener serves them behind the local token and the remote listener behind a device credential, as every other path of version 1:

| Method | Path | Request body | Response body |
| --- | --- | --- | --- |
| `GET` | `/v1/sources/{source_id}/schema` | none | `SourceSchemaResponse` |
| `GET` | `/v1/sources/{source_id}/semantic-model` | none | `SemanticModelResponse` |
| `POST` | `/v1/sources/{source_id}/resolve-terms` | `ResolveTermsRequest` | `ResolveTermsResponse` |
| `POST` | `/v1/sources/{source_id}/validate` | `ValidateStatementRequest` | `ValidateStatementResponse` |
| `GET` | `/v1/sources/{source_id}/knowledge` | none | `VerifiedKnowledgeResponse` |

They are the `*_PATH` constants of `noetaxis_protocol::local` with their `*_path` functions, and the records are new types of `noetaxis_protocol::message`: `SchemaTable`, `SchemaColumn`, `ColumnConstraint`, `SemanticEntity`, `SemanticDimension`, `SemanticMeasure`, `TermMatch`, `TermTarget`, `StatementRoute` and `KnowledgeItem`.
One error code is new, `source_not_discovered` with HTTP status 409, for a source whose graph has no recorded revision; the operations otherwise refuse with the existing `unknown_source`, `source_unavailable`, `secret_unavailable` and `invalid_request`.
No existing path, type, field or code changes.

The five operations change nothing: no store write, no graph write, no event, no block, query or artifact.
So none takes an idempotency key or an admission, and the two that take a body are `POST` only because a `GET` has no body.
Four of them read only the source's graph file, through `GraphStore::open_existing` and `GraphStore::view`, in the daemon's module `service/knowledge.rs`:

- the schema is the view's table and column nodes, with a `foreign_key` constraint on a column for each relationship the source declares from it; an inferred relationship is no constraint, and discovery records no primary key;
- the semantic model is `GraphView::semantic_model`;
- term resolution is `build_term_catalog` on that model and `resolve_terms` with no vectors, at most 5 matches by default and 50 at most;
- the verified knowledge is every node of the view with status `declared` or `approved`, in view order, each with its status and an approved one with its latest decision, `accepted` or `rejected`.

Validation opens the source as a query would, routes it with `route` and runs the connector's `check_statement` inside `with_connection`; it never calls `execute`.
A statement the check refuses is answered, not refused: `read_only` false with the refusal `read_only` for a write or several statements, or `query_failed` for a statement the connector cannot parse.

## Trade-offs

Paths by source ID keep the protocol uniform but leave the workspace check to a client bound to a workspace; an authenticated client can read any source's schema, as it can already show any source.
Validation opens the source each time, as a query would, so it costs a connection, to a PostgreSQL server too, and fails with `source_unavailable` when the source does not open; in exchange it answers with the same check and the same route an execution would use.
Answering a refused statement in a 200 response, instead of an error, lets a client see the route of a statement the connector refuses; a client has to read `read_only` rather than the status.

## Limitations

- Term resolution is lexical only; the daemon holds no embedding and computes none.
- The schema lists declared foreign keys only; primary keys and unique constraints are not in the graph, so they are not answered.
- The verified knowledge answers whole graph nodes, not edges; an edge between two verified nodes is implied, not listed.
- A statement the check accepts can still fail when it runs, for example when the engine refuses it; validation does not promise that it runs.

## Reversibility

The five paths and the code are additions; removing one would be a change of version 1 and needs version 2.
Adding a field to a response, such as primary keys once discovery records them, is compatible inside version 1.
Workspace-scoped aliases of the paths can be added later without removing these.

## Evidence

- The paths, records and code: `crates/noetaxis-protocol/src/local.rs`, `src/message.rs` and `src/error.rs`, with the unit tests `versioned_paths_sit_under_the_v1_prefix_and_fill_their_parameters`, `discovery_read_bodies_round_trip_and_ignore_unknown_fields`, `known_codes_round_trip_and_are_distinct` and `statuses_follow_the_kind_of_error`.
- The documentation: [v1.md](../protocol/v1.md), "Paths", "Errors", the records "Source schema", "Semantic model", "Term match", "Statement route" and "Knowledge item", and the section "Reading a discovered source"; `crates/noetaxis-protocol/tests/doc_examples.rs` parses every example as its type and requires an example of each new type, and `tests/doc_completeness.rs` requires the document to name every new path and the new code with its status.
- The daemon: `crates/noetaxis-daemon/src/service/knowledge.rs` and the routes in `src/transport/http.rs`, tested against a real `noetaxisd run` by `crates/noetaxis-daemon/tests/discovery_reads.rs`:
  `a_discovered_source_answers_its_schema_model_terms_and_knowledge_and_changes_nothing` (each operation's content, and the snapshot and the fixtures' bytes unchanged);
  `a_source_without_discovery_and_an_unknown_source_are_refused_with_their_codes` (`source_not_discovered`, `unknown_source`, and two events for a discovery and a removal, none for the reads);
  `validation_routes_a_read_and_refuses_every_write_without_running_anything` (the route of a `SELECT`, `read_only` for `INSERT`, `UPDATE`, `DELETE`, `DROP` and two statements on SQLite and DuckDB, the workspace's sequence number, blocks, queries and artifacts and the sources' bytes unchanged, and no statement in the daemon's output);
  `verified_knowledge_holds_the_declared_and_approved_items_and_nothing_else` (decisions made through `GraphStore::decide` on the daemon's graph file, an inferred relationship shown by the source and absent from the knowledge);
  `the_reads_are_served_on_the_remote_listener_to_an_enrolled_device_only` (an enrolled device over pinned TLS, refused without a credential and with the local token).
