# ADR 0036: The agent query operation is additive to protocol version 1

Status: Accepted (2026-12-18)

## Context

The agent query of [ADR 0034](0034-agent-request-identification-and-attribution.md) and the artifact provenance of [ADR 0035](0035-artifact-provenance.md) change the session protocol: a new path, new request and response bodies, new fields on the `Query` and `Artifact` records and a new field in event payloads.
The [protocol index](../protocol/README.md) lets a version grow only by changes a reader of that version keeps working with: a new field, which a reader ignores; a new event type, which a reader skips; a new error code; a new path.
Anything else is a new version, with its own document, which the daemon would serve beside version 1.
[ADR 0030](0030-protocol-read-operations-for-discovery.md) added the read operations of discovery to version 1 under the same rules.

The readers of version 1 are the daemon itself, `noetaxis daemon`, the MCP server and the tests; every one of them parses with the types of `noetaxis-protocol`, none of which refuses an unknown field.

## Alternatives

- **Protocol version 2.**
  It would let the new fields be required and the operation change existing bodies.
  Rejected: nothing existing needs to change, and a second version would make the daemon serve two documents and every client negotiate again for no reader's benefit.
- **Required fields in version 1, `attribution` on every query and `provenance` on every artifact.**
  Rejected: a reader of version 1 that talks to an earlier daemon would fail to parse that daemon's queries and artifacts, which is the incompatibility the rules forbid.
- **Optional fields and a new path in version 1.**
  This is the chosen option.

## Choice

The change is additive to version 1, and `PROTOCOL_VERSION` and `SUPPORTED_VERSIONS` stay as they are:

- the path `POST /v1/sessions/{session_id}/agent-queries` (`local::AGENT_QUERIES_PATH`), with `AgentQueryRequest` and `AgentQueryResponse`;
- `Query.attribution`, an optional `Attribution`, serialized only for the query of an agent request and read as absent when missing (`serde(default, skip_serializing_if)`), so every query a client saw before serializes exactly as before;
- `Artifact.provenance`, an optional `ArtifactProvenance`, which the daemon sends with every artifact and which reads as absent when missing;
- the `attribution` field of the payloads of an agent query's events, which no event of any other request has; an event payload is an object whose unknown keys a reader ignores;
- `Principal`, tagged by `type`, with an unknown variant for a type a newer daemon adds.

No error code, event type, close reason or stream message is added by this change.
Every documented example of [v1.md](../protocol/v1.md) round-trips through the types, the earlier ones unchanged except the two artifact examples, which now show the `provenance` the daemon sends.

## Trade-offs

A reader cannot tell from the version alone whether a daemon serves agent queries; it learns it from the path's answer, `not_found` on an earlier daemon.
Optional fields leave the "absent" case to every reader, which the types make explicit with `Option`.

## Limitations

- A client of an earlier daemon that calls the new path gets `not_found`, not a message naming the missing operation.

## Reversibility

A later version 2 could make the fields required; version 1 would keep them optional for as long as it is supported.

## Evidence

- `crates/noetaxis-protocol/tests/doc_examples.rs`, `every_protocol_document_example_parses_as_its_marked_type`: every example of v1.md, the new `Attribution`, `ArtifactProvenance`, `AgentQueryRequest` and `AgentQueryResponse` included, parses and serializes back to itself.
- `crates/noetaxis-protocol/tests/doc_completeness.rs`, `version_1_document_names_every_error_code_event_type_close_code_stream_message_and_path`: v1.md names the new path.
- `crates/noetaxis-protocol/src/message.rs`, test `agent_query_bodies_attribution_and_provenance_round_trip_and_ignore_unknown_fields`: the new bodies round-trip and ignore unknown fields, a query and an artifact without the new fields read them as absent, and an unknown principal type reads as unknown.
- `crates/noetaxis-protocol/src/message.rs`, test `every_record_and_body_ignores_unknown_fields`: every earlier record and body, without the new fields, still serializes back to the same JSON value.
- `crates/noetaxis-daemon/tests/agent_queries.rs`, `an_agent_query_records_what_a_clients_query_records_with_its_attribution_throughout`: a client's query, its artifact and its events carry no attribution.
