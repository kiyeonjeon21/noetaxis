# ADR 0032: MCP agent identity and attribution

Status: Accepted (2026-12-18)

## Context

`noetaxis mcp` ([ADR 0031](0031-mcp-server-placement-and-transport.md)) lets an external agent read a workspace's sources through the daemon.
Section 18 of [master-prompt.md](../master-prompt.md) asks for an explicit policy for unattended agent execution, and later Phase 5 milestones add state-changing tools, approvals and the policy engine ([ADR 0027](0027-phase-5-crate-boundary.md)); each of them needs to know who acts.
So this milestone decides what the identity of an MCP connection is, before any tool changes anything.

What the server knows of its agent:

- the `clientInfo` of the MCP `initialize` request, a name and a version the agent reports about itself, which rmcp keeps as the peer's information (`src/handler/server.rs`, line 434);
- the credential the server itself presents to the daemon: the local token of the state directory, which only the user running the daemon can read ([ADR 0019](0019-local-transport-and-local-authentication.md)), or the device credential of an enrolled device ([ADR 0025](0025-remote-transport-and-device-authentication.md));
- the workspace and the session it was started with, which it checks at startup.

## Alternatives

- **The self-reported client name as the identity.**
  Any process that launches `noetaxis mcp` can report any name, and nothing checks it.
  Rejected as an identity: a policy keyed by it could be satisfied by claiming a name.
- **A credential per agent, issued and checked by the daemon.**
  It would let the daemon tell two agents of the same user apart and revoke one.
  Rejected for now: it needs an agent registry and its enrollment in the daemon, which belong with the policy engine and approvals of a later milestone, and the read tools of this milestone change nothing that needs it.
- **The principal the daemon authenticates, plus the bound workspace and session.**
  This is the chosen option.

## Choice

The identity of an MCP connection is:

- the principal the daemon authenticates on every request of the server: the local owner, for a server that presents the local token, or the enrolled device by its device ID, for a server that presents a device credential;
- the workspace and the session the server is bound to, given as `--workspace` and `--session` and checked at startup.

The daemon sees each tool call as requests of that principal, as it sees the requests of `noetaxis daemon`; the server adds no credential and no privilege of its own, and a device the daemon revoked gets no answer through it.
The client name the agent reports in the handshake is a label only: this milestone uses it for nothing, records it nowhere and decides nothing by it, and a later milestone may show it beside the identity, never instead of it.

### Attribution

The tools of this milestone only read: no tool records an event, a block, a query or an artifact ([ADR 0033](0033-mcp-read-tools-and-output-bounds.md)), so there is nothing to attribute yet.
Attributed events arrive with the first state-changing tool: the milestone that adds it extends the session protocol so that the change it records carries the principal, the workspace and session of the MCP binding, and the client label marked as reported by the client, and records that change in a record of its own.

## Trade-offs

The identity is as strong as the daemon's authentication, with no new secret to keep or leak.
In exchange, two agents run by the same user on the same machine, or on the same enrolled device, have the same principal; only their bound session, which the user chooses, tells them apart.

## Limitations

- The daemon cannot tell the requests of an MCP server from those of `noetaxis daemon` run by the same principal.
- The session binding is checked when the server starts and not again, so a session closed later does not stop the server.
- The client label is not verified, and it is not kept.

## Reversibility

Adding a per-agent credential later narrows the identity and keeps this one as its outer part: an agent credential would be issued to a principal for a workspace.
Recording the client label is an additive field of the attributed event that the first state-changing tool adds.

## Evidence

- `crates/noetaxis-cli/src/mcp.rs`: the binding, checked at startup by `Binding::check`, and every tool call made through `Binding::connect`, with the flags and credential files of `noetaxis daemon`; nothing in the module reads the peer's `clientInfo`.
- `crates/noetaxis-cli/tests/daemon_mcp.rs`, `a_workspace_or_session_that_is_not_open_is_refused_at_startup`: an unknown workspace, an unknown session, a session of another workspace and a closed session are refused before the server serves anything.
- `crates/noetaxis-cli/tests/daemon_mcp.rs`, `the_server_completes_the_handshake_lists_its_tools_and_answers_every_tool` and `validate_sql_routes_a_read_and_refuses_every_write_without_running_anything`: the workspace's snapshot, its sequence number, blocks, queries and artifacts, is the same after every read tool was called, so the read tools record nothing to attribute; the query tool that records state and its attribution are [ADR 0034](0034-agent-request-identification-and-attribution.md)'s.
