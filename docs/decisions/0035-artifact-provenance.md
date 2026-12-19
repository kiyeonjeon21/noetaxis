# ADR 0035: Artifact provenance

Status: Accepted (2026-12-18), amended by 0041

## Context

[ADR 0023](0023-artifact-storage-and-portable-export.md) records an artifact's metadata, among it `source`, the provenance of its rows: the source's ID, its name and kind when the result was read, and the engine the query ran on.
It says where the rows came from, not who asked for them or where in the workspace they were produced.
With agent queries ([ADR 0034](0034-agent-request-identification-and-attribution.md)), an artifact can be the result of an agent's request, and every attached client, local or device, has to be able to tell so from the artifact itself, as it can from the query and the events.

The artifact record already names its query (`query_id`) and its query's SQL block (`block_id`), and a reader could follow the query to its attribution.
A reader that holds only the artifact, such as an MCP tool that inspects it by ID or a future export of one artifact, could not.

## Alternatives

- **No new field; a reader follows `query_id` to the query's attribution.**
  Rejected: the question "who produced this" would need a second request, and an artifact read alone would carry no answer.
- **Put the attribution into the existing `source` object.**
  Rejected: `source` describes the data source of the rows; mixing the requester into it would change the meaning of a documented object of version 1.
- **A `provenance` object of its own on the artifact, filled by the daemon from its records.**
  This is the chosen option.

## Choice

The protocol's `Artifact` gains `provenance`, an `ArtifactProvenance`:

- `agent`: the attribution of the agent query that produced the artifact, or null for an artifact of any other query;
- `session_id`: the session of the producing query;
- `query_id`: the producing query;
- `origin_block_id`: the block the artifact was derived from, null in this version, where every artifact comes from a query; it is the place a later derived artifact names its origin.
  [ADR 0041](0041-claude-code-adapter.md) now fills it with the Agent block whose MCP server made the agent query that produced the artifact, and leaves it null for every other artifact.

The daemon fills it on every read of an artifact, its show, the snapshot and the attach (`protocol_artifact` in `service/artifacts.rs`): `agent` from the attribution the store copied to the artifact's row when its query completed (store migration step 6, the `attribution` column of `artifacts`), the session and the query from the records.
An artifact recorded before step 6 has no attribution and reads with `agent: null`; its session and query are known from its query, so its provenance is otherwise complete.
The copy on the artifact's row, rather than a read through the query at each show, keeps the provenance a property of the artifact, which never changes (its table has a trigger that refuses every update), and lets an export read it from the artifact rows alone.

`provenance` is optional in the protocol type, so an artifact from a daemon that did not send it reads as having none ([ADR 0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md)).

## Trade-offs

The attribution is stored twice, with the query and with its artifact; both are written once and never changed, so the copies cannot drift.
Every artifact grows by a small object on the wire.

## Limitations

- `origin_block_id` is always null in this version.
  Resolved by [ADR 0041](0041-claude-code-adapter.md): it names the Agent block of an agent query made by that block's MCP server.
- The provenance names the principal and the label of the request, not which agent process ran it (ADR 0034, "Limitations").

## Reversibility

A later derived artifact fills `origin_block_id` without a new field, as the Agent blocks of [ADR 0041](0041-claude-code-adapter.md) now do.
Dropping the copy on the artifact's row would make the daemon read the query instead, with the same answer on the wire.

## Evidence

- `crates/noetaxis-daemon/tests/agent_queries.rs`, `an_agent_query_records_what_a_clients_query_records_with_its_attribution_throughout`: the agent's artifact names the attribution, the session and the query with a null origin block, the client's artifact names its session and query with a null agent, and the snapshot holds both provenances.
- `crates/noetaxis-daemon/tests/agent_queries.rs`, `agent_queries_of_a_local_client_and_a_device_are_attributed_to_each_and_read_alike_by_both`: the local client and the device read the same provenance of each artifact.
- `crates/noetaxis-daemon/tests/store_migrations.rs`, `a_version_5_store_with_data_is_migrated_to_version_6_and_its_queries_and_artifacts_have_no_attribution`: an artifact recorded at schema version 5 opens after the migration, and reads, from the store and from an unmigrated copy as the export reads it, with no attribution.
- `crates/noetaxis-protocol/src/message.rs`, test `agent_query_bodies_attribution_and_provenance_round_trip_and_ignore_unknown_fields`: an artifact without `provenance` reads it as absent.
