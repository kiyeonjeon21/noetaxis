# ADR 0034: Agent request identification and attribution

Status: Accepted (2026-12-18)

## Context

[ADR 0032](0032-mcp-agent-identity-and-attribution.md) made the identity of an MCP connection the principal the daemon authenticates, the local owner or an enrolled device, plus the workspace and session the server is bound to.
It left attribution to the first state-changing tool: that milestone extends the session protocol so that the change it records carries the principal, the workspace and session, and the client label marked as reported by the client.
This milestone adds that tool, the execution of a read-only query by an agent, and the daemon has to know which requests are an agent's, record who made them, and apply its query policy to them.

What the daemon knows of a request:

- the listener it arrived on: the local listener admits only the local token ([ADR 0019](0019-local-transport-and-local-authentication.md)), the remote listener only the credential of an enrolled device, which the device check puts into the request as the device's ID before any route runs ([ADR 0025](0025-remote-transport-and-device-authentication.md), `transport/device.rs`);
- the path, with the session the request acts in, and through the session the workspace;
- the body, which the client writes as it likes.

The MCP server knows one more thing, the `clientInfo` name and version the agent reports in the MCP handshake, which nothing verifies (ADR 0032).

## Alternatives

### How a request is identified as an agent's

- **A flag or an agent field in the body of the existing operations.**
  Creating an SQL block and executing it would take an optional marker that the MCP server sets.
  Rejected: any client could leave the marker out and run the same statement without the attribution and without the policy, so the policy would bind only clients that choose to be bound.
- **A header naming the agent, such as `X-Agent`.**
  Rejected for the same reason: it is something a client sends or does not send.
- **An operation of its own, whose every request is an agent request.**
  The daemon serves one path for agent queries; whoever calls it, the MCP server or any other protocol client, local or device, gets the attribution and the policy, and there is nothing to leave out.
  The cost is a second way to create an SQL block, which the operation keeps small by reusing the creation's checks and the execution's driver.
  This is the chosen option.

### What identifies the agent

- **The self-reported client name.**
  Rejected as an identity for the reason of ADR 0032: anyone can report any name.
- **A per-agent credential, issued and checked by the daemon.**
  It would tell two agents of one principal apart and let one be revoked alone.
  Rejected for now, as in ADR 0032: it needs an agent registry and its enrollment, and nothing in this milestone decides anything per agent rather than per principal and workspace.
- **The principal the daemon authenticated, the workspace and session of the request, and the client label kept apart as reported.**
  This is the chosen option.

## Choice

`POST /v1/sessions/{session_id}/agent-queries` ([v1.md](../protocol/v1.md), "Run an agent query") is the agent query operation, served on both listeners.
The operation is the mark: every request to it is an agent request.

The daemon records an attribution with every agent query, `Attribution` in `noetaxis-protocol`:

- `kind`: `agent`;
- `principal`: `{"type": "local_owner"}` for a request of the local listener, `{"type": "device", "device_id": "dev_..."}` for one of the remote listener, taken from the listener (`Connection.caller`) and from the `AuthenticatedDevice` the device check put into the request, never from the body;
- `workspace_id` and `session_id`: the session of the path and its workspace, read from the store;
- `client`: the body's optional client label, its `name` and `version`, with `reported_by: "client"`, or null.

The label is bounded (a name of 1 to 128 bytes, a version of at most 128 bytes, no control character, so it cannot imitate another line or field of a log or a display) and otherwise taken as given; it decides nothing.

The attribution is stored with the query (store migration step 6, the `attribution` column of `queries`, which a trigger keeps unchanged), copied to the query's artifact when it completes, and put as an `attribution` field into the payload of every event of the query: its SQL block's and its Table block's `block.created`, each `query.*` event and its `artifact.created`.
No event of any other request has the field, so every payload a client compared before is unchanged.

The idempotency fingerprint of the operation holds the principal with the session and the body, so a key one principal used is refused to another as `idempotency_key_reused` instead of answering it the other's response.

## Trade-offs

The identity is as strong as the daemon's authentication and adds no secret.
Two agents of the same principal in the same session are told apart only by their client labels, which are not verified.
A second operation creates SQL blocks; its checks are those of the creation (`check_statement` in `service/queries.rs`) and its query runs through the same driver as an executed block's, so there is no second execution path to keep in step.

## Limitations

- An agent that holds the local token or a device credential can also use the operations that are not agent requests, such as creating and executing an SQL block directly, which bypasses the attribution and the policy; the MCP server offers no tool for them, and an agent runtime that runs arbitrary commands as the user is outside what the daemon can tell apart (ADR 0032, "Limitations").
- The client label is not verified.
- An enrolled device is one principal for every agent on it.

## Reversibility

A per-agent credential later narrows the principal: it would be a new `Principal` type, which a reader of version 1 already keeps as unknown.
A flag on the other operations can still be added; the dedicated path stays the one a policy cannot be skipped on.

## Evidence

- `crates/noetaxis-daemon/tests/agent_queries.rs`, `agent_queries_of_a_local_client_and_a_device_are_attributed_to_each_and_read_alike_by_both`: a local request is attributed to `local_owner` and a device's to `device` with its ID; a local request whose label names the device's ID is still `local_owner`, with the label only under `client`; both readers, local and device, read both attributions on the queries, the artifacts and the events; the device sending the local request's key and body is refused as reused.
- `crates/noetaxis-daemon/tests/agent_queries.rs`, `an_agent_query_records_what_a_clients_query_records_with_its_attribution_throughout`: the agent query records the same event types in the same order as a client's query, each with the attribution, and the client's events have none; the log holds neither the statement nor the label.
- `crates/noetaxis-daemon/tests/agent_queries.rs`, `the_agent_query_route_refuses_a_bad_request_and_writes_nothing`: an empty name, a name past 128 bytes and a label with a line break are refused with `invalid_request`, and nothing is written.
- `crates/noetaxis-daemon/tests/store.rs`, `an_agent_query_is_written_with_its_block_in_one_keyed_transaction_and_attributed_throughout`: the store writes the block and the query in one keyed transaction with two attributed events, and the attribution reaches every later event of the query and its artifact.
- `crates/noetaxis-daemon/tests/store_migrations.rs`, `the_queries_and_artifacts_tables_hold_what_their_records_need`: an attribution is a JSON object and a query's cannot be changed.
