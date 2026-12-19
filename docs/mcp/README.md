# The noetaxis MCP server

`noetaxis mcp` is a Model Context Protocol server over stdio.
An external agent launches it as a child process and talks MCP to it on its stdin and stdout.
It is bound to one workspace and one open session of a running `noetaxisd`, and it offers read-only discovery tools over the data sources of that workspace, a tool that runs one read-only query, a tool that reads the query's result by pages, and a tool that proposes a correction of a source's graph for a person to approve.
The discovery tools and `inspect_artifact` change nothing and record no event.
`execute_query` runs one read-only statement as a query of the bound session, which the daemon records in the workspace, attributed to the agent, for every attached client to see; it never changes a data source, a source registration, a graph or the query policy.
`propose_semantic_correction` records a pending approval and waits for a person's decision; only a person's approval changes the graph, and no tool answers an approval.
Bound to an Agent block, as the daemon's run-local MCP configuration of a Claude Code turn launches it, the server also offers `permission_prompt`, the tool Claude Code asks before it uses a tool ("Agent blocks").

The server reaches the daemon only through the session protocol and the same client as `noetaxis daemon`, as a local client or as an enrolled device, so every tool call passes the daemon's authentication.
It is part of the `noetaxis` binary and never depends on the daemon's crate.

- [tools.md](tools.md) documents each tool: its purpose, its exact input schema, its caps, its result and an example call with its result.
- [ADR 0030](../decisions/0030-protocol-read-operations-for-discovery.md) records the protocol operations the tools use.
- [ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md) records where the server lives and its stdio transport, and why it does not serve Streamable HTTP.
- [ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md) records the identity of an MCP connection.
- [ADR 0033](../decisions/0033-mcp-read-tools-and-output-bounds.md) records the tool set, the output bounds and the error shape.
- [ADR 0034](../decisions/0034-agent-request-identification-and-attribution.md) records how the daemon identifies and attributes an agent query.
- [ADR 0037](../decisions/0037-query-policy-engine.md) records the query policy of agent queries, its limits and its defaults.
- [ADR 0038](../decisions/0038-mcp-query-tools.md) records the two query tools, the idempotency key the agent gives, the preview and page caps, and the wait for a query's end.
- [Session protocol version 1](../protocol/v1.md), "Approvals", specifies the correction proposal, the approval and its decision, and the approval timeout, and "Agent blocks" the tool permissions of an Agent block.
- [ADR 0041](../decisions/0041-claude-code-adapter.md) records the Claude Code adapter, its run-local MCP configuration and the permission prompt mechanism.

## Launching

The agent starts the server; a person never runs it in a terminal except to try it.
Every launch names the workspace and the session the server is bound to:

```sh
noetaxis mcp --workspace <WORKSPACE_ID> --session <SESSION_ID>
```

`noetaxis daemon workspace list` prints the workspaces with their IDs, and `noetaxis daemon session create <WORKSPACE_ID>` creates an open session and prints its ID.
The workspace must exist and the session must be one of its sessions and open when the server starts.
Every tool answers about the sources of that workspace only, and a source of another workspace is refused as an unknown one.

### As a local client

On the daemon's machine, the server finds the daemon as `noetaxis daemon` does: the address and the local token are read from the files `listen-address` and `local-token` of the daemon's state directory.
The state directory is `--state-dir`, else the variable `NOETAXIS_STATE_DIR`, else the default state directory of `noetaxisd`:

```sh
noetaxis mcp --state-dir <STATE_DIR> --workspace <WORKSPACE_ID> --session <SESSION_ID>
```

`--address` and `--token-file` name the address and the token file instead, for a daemon whose state directory is elsewhere.
The token itself is never a flag value, and the server never prints it.

### As an enrolled device

On another machine, the server reaches the daemon's remote listener over TLS pinned to the daemon's certificate, with the credential of an enrolled device.
On the daemon's machine, start the daemon with a remote listener and issue a single-use enrollment token:

```sh
noetaxisd --state-dir <STATE_DIR> run --remote-listen <HOST:PORT>
noetaxisd --state-dir <STATE_DIR> device token
```

On the device, enroll once with the line `device token` printed, which writes the credential file with mode 0600:

```sh
noetaxis daemon --device <DEVICE_FILE> enroll --name <NAME> '<PAYLOAD>'
```

Then launch the server with that credential file alone, without a state directory and without a local token:

```sh
noetaxis mcp --device <DEVICE_FILE> --workspace <WORKSPACE_ID> --session <SESSION_ID>
```

The variable `NOETAXIS_DEVICE` names the credential file when `--device` is absent and neither `--state-dir` nor `--token-file` is given.
The server trusts only a certificate with the fingerprint in the credential file, so a daemon with another certificate gets no request, and a device the daemon revoked gets no answer.
The operator guide, [docs/guides/operator.md](../guides/operator.md), describes the remote listener and enrollment in full.

### Flags

| Flag | Meaning |
| --- | --- |
| `--workspace <WORKSPACE_ID>` | The workspace the server is bound to; required. |
| `--session <SESSION_ID>` | The session of that workspace the server is bound to, open when the server starts; required. |
| `--agent-block <BLOCK_ID>` | The Agent block of that session the server runs for, which adds `permission_prompt` and names the block in every query ("Agent blocks"). |
| `--state-dir <DIR>` | The daemon's state directory, for a local client. |
| `--address <HOST:PORT>` | The daemon's address, instead of the one in the `listen-address` file or in the device credential file. |
| `--token-file <FILE>` | The file that holds the local token, instead of the `local-token` file of the state directory. |
| `--device <FILE>` | The credential file of this machine as an enrolled device; it conflicts with `--state-dir` and `--token-file`. |
| `--max-items <N>` | The items cap of every result, from 1 to 200; 200 by default. |
| `--max-bytes <BYTES>` | The bytes cap of every result, from 256 to 65536; 65536 by default. |

The caps flags can only lower the caps: a value above the default or below the lowest is a usage error.

### Startup, output and exit

At startup the server connects to the daemon once and checks the workspace, the session and, with `--agent-block`, the Agent block.
A daemon it cannot find or reach, a workspace the daemon does not know, a session that is not one of the workspace's sessions, a closed session and an Agent block that is not one of the session's are each one `error:` line on stderr and exit status 1, before the server reads stdin.
A usage error, such as a cap out of its range, is exit status 2.
After the check, stdout carries only MCP messages, one JSON-RPC message per line, and anything else goes to stderr.
The server exits with status 0 when its stdin closes.

Each tool call opens its own connection to the daemon and finds the daemon again from the flags, the variables and the files.
So a daemon that stopped while the server runs is a tool error with the code `daemon_unreachable`, and a later call succeeds once a daemon runs again on the same state directory.

The server introduces itself in the MCP handshake as `noetaxis`, with the version of the binary, and declares the tools capability only.

## An agent configuration that changes no global configuration

An agent that reads its MCP servers from a file given on its command line can use `noetaxis mcp` for one run without a change to its global or project configuration.
Write the file anywhere, for example next to the work it is for, with the IDs of the workspace and the session:

<!-- example-config -->
```json
{
  "mcpServers": {
    "noetaxis": {
      "command": "noetaxis",
      "args": [
        "mcp",
        "--workspace",
        "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
        "--session",
        "ses_01jfz8n2a7b8c9d0e1f2g3h4j5"
      ]
    }
  }
}
```

Claude Code loads such a file for one session with `claude --mcp-config <FILE>`, and `--strict-mcp-config` makes it use only the servers of that file.
For an enrolled device, add `--device` and the credential file's path to `args`; for a daemon with a state directory that is not the default, add `--state-dir` and its path.
`command` is the `noetaxis` binary on the agent's `PATH`, or its absolute path.

## Results

A successful tool result is one JSON object.
It is the result's structured content and, as the same compact JSON text, its one text content.
It holds the fields that say what it answers, such as `source_id` and `revision`, one array of items, such as `tables`, `relationships` or the `rows` of a query result, and the boolean `truncated`, which every successful result carries.
The result of `propose_semantic_correction` answers one outcome and has no array of items, so its `truncated` is always false.
The answer of `permission_prompt` is the one exception: it has the shape Claude Code reads from a permission prompt tool, without `truncated`, and the caps do not apply to it ("Agent blocks").
It is only the JSON text of its one text content, with no structured content, since Claude Code 2.1.353 refuses a permission answer that has any, with "Permission prompt tool returned an invalid result".

### Caps and `truncated`

Two caps bound every result, the same for every tool:

| Cap | Default and highest | Lowest | Flag | What it bounds |
| --- | --- | --- | --- | --- |
| items | 200 | 1 | `--max-items` | the number of items in the result's array |
| bytes | 65536 | 256 | `--max-bytes` | the length in bytes of the result's compact JSON text |

The server keeps the longest prefix of the items, in the daemon's order, that fits both caps.
It drops whole items from the end and never cuts inside an item, a string or a UTF-8 sequence, so the result is always valid JSON.
`truncated` is true exactly when an item was dropped, and false when the result holds every item.
`validate_sql` checks only the statements within the items cap, and its result is `truncated` when it was given more.
A result whose fields alone, without any item, exceed the bytes cap is the tool error `result_too_large`.

The items of `execute_query` and `inspect_artifact` are rows, so a row is kept or dropped whole and the items cap is also their rows cap.
`execute_query` answers a preview of at most 50 rows and never the whole result, and `inspect_artifact` a page of at most `limit` rows, 50 by default and 200 at most; the caps can answer fewer.
An agent that sees `truncated: true` narrows its question, for example with `describe_table` for one table, or with the `table` argument of `list_relationships`, or, for rows, reads on with `inspect_artifact` from the `next_offset` it answered; no discovery tool pages.

## Queries and the query policy

`execute_query` sends one agent query to the daemon, the session protocol's `POST /v1/sessions/{session_id}/agent-queries`, with the statement, the source, the idempotency key the agent gave and the client label the agent reported in its MCP handshake.
The daemon decides it under the workspace's query policy, records it, runs it through its execution path and the connector's read-only check, and keeps its result as an artifact; the server waits up to 60 seconds for the query to end and then reads the artifact's first page.
The policy is enforced by the daemon for every agent query, whoever sends it, not by this server:

| Limit | Default | Past it |
| --- | --- | --- |
| rows | 10000 | The artifact keeps the first rows, and `artifact_truncated` is true. |
| bytes | 16777216 | The artifact keeps the rows that fit, and `artifact_truncated` is true. |
| statement timeout | 30000 ms | The query fails with `statement_timeout` and keeps nothing. |
| allowed sources | every source of the workspace | The query is refused with `policy_denied` before anything is recorded. |

A write or several statements in one fail with `read_only` under any policy.
An administrator sets the policy of a workspace on the daemon's machine, beside the running daemon, with `noetaxisd workspace policy set <WORKSPACE_ID>` and its flags `--max-rows`, `--max-result-bytes`, `--statement-timeout-ms`, `--allow-source` and `--allow-all-sources`; `noetaxisd workspace policy show` prints it and `reset` brings the defaults back.
No tool and no request of the session protocol changes it, so an agent cannot loosen it, whatever its statements, its arguments or the rows it reads say.
The text of a statement, of its comments and literals, of the client label and of the rows decides nothing: the same query with and without instructions in it has the same outcome and the same error code.

A query the policy denies is a tool error like any other:

<!-- example-error -->
```json
{
  "error": {
    "code": "policy_denied",
    "message": "the query policy of workspace ws_01jfz8m7r1n5c2h3k4p5q6r7s8 does not allow source src_01jfz8v7c8d9e0f1g2h3j4k5m6"
  }
}
```

### Retrying

The idempotency key is the agent's to choose, new for each new query.
A call with the same key and the same arguments answers the same query and records nothing more: after a `query_still_running` error, after a lost answer or after the server restarted.
The same key with another statement or source is refused with `idempotency_key_reused`, and so is a key another principal, such as another enrolled device, already used.
A refused request, such as one the policy denied, keeps no key, so the same key can be used again once the policy allows it.

## Proposals and approvals

`propose_semantic_correction` proposes a verdict, `accepted` or `rejected`, on one relationship of a discovered source's graph, named by the key `list_relationships` gives.
It sends one correction proposal to the daemon, the session protocol's `POST /v1/sessions/{session_id}/correction-proposals`, with the source, the key, the verdict, the agent's reason, the idempotency key the agent gave and the client label the agent reported in its MCP handshake.
The daemon checks that the source is one of the workspace's, that it was discovered and that its graph holds the relationship, and records a pending approval attributed to the agent, with an `approval.requested` event every attached client receives.
A semantic correction always needs a person's approval, under every setting of the workspace, and nothing is written to the graph while the approval is pending.

The call then blocks until the approval is settled:

- a person approves it, with `noetaxis daemon approval approve <APPROVAL_ID>` on the daemon's machine or with `--device` on an enrolled device, and the daemon records the verdict in the graph, with the person as the decider; the call answers `approved`;
- a person denies it, with `noetaxis daemon approval deny <APPROVAL_ID>`, and nothing changes; the call answers `denied`;
- no one decides within the workspace's approval timeout, which denies it and never approves, and nothing changes; the call answers `timed_out`.

`noetaxis daemon approval list <WORKSPACE_ID> --pending` and `noetaxis daemon approval watch <WORKSPACE_ID>` show a person what waits, with the agent's reason.
The timeout is 300000 ms (5 minutes) by default; an administrator sets it per workspace, from 100 ms to one day, with `noetaxisd workspace approvals set <WORKSPACE_ID> --timeout-ms <N>`, and `noetaxisd workspace approvals show` prints it.
The server answers within a fraction of a second of the decision, as it reads the approval with pauses of at most 250 ms, and waits at most the approval's own timeout and 5 seconds more.

The server offers no way to answer: no tool lists, shows, approves or denies an approval, and the proposal takes no decision, so the agent that proposed cannot settle its own proposal through the server.
The decider is always the principal the daemon authenticated for the decision, the local owner or an enrolled device, never something a request says.

An MCP client has its own timeout for a tool call, which may be shorter than the approval timeout; Claude Code, for example, reads it from the variable `MCP_TOOL_TIMEOUT`, in milliseconds.
When the client stops waiting, the approval stays pending in the daemon, and a person can still decide it.
Calling the tool again with the same `idempotency_key` and arguments reaches the same approval, records nothing more and waits for it again, or answers its outcome at once once it is settled; the same key with other arguments is refused with `idempotency_key_reused`.
A refused proposal records no approval:

<!-- example-error -->
```json
{
  "error": {
    "code": "unknown_relationship",
    "message": "the graph of source src_01jfz8v7c8d9e0f1g2h3j4k5m6 holds no relationship with the key Nope.id->Orders.id"
  }
}
```

## Agent blocks

An Agent block is a Claude Code session the daemon runs headless in a session ([session protocol version 1](../protocol/v1.md), "Agent blocks"; [ADR 0041](../decisions/0041-claude-code-adapter.md)).
For each of its turns the daemon writes a run-local MCP configuration in its own state directory, owner-only, which names this server bound to the block's workspace, session and block, and holds no secret, as the server reads the local token from the state directory:

<!-- example-config -->
```json
{
  "mcpServers": {
    "noetaxis": {
      "type": "stdio",
      "command": "/usr/local/bin/noetaxis",
      "args": [
        "mcp",
        "--state-dir",
        "/var/lib/noetaxis",
        "--workspace",
        "ws_01jfz8m7r1n5c2h3k4p5q6r7s8",
        "--session",
        "ses_01jfz8n2a7b8c9d0e1f2g3h4j5",
        "--agent-block",
        "blk_01jfz94a5b6c7d8e9f0g1h2j3k"
      ]
    }
  }
}
```

Claude Code runs with that file alone (`--mcp-config` and `--strict-mcp-config`), in Manual mode whatever mode the user's settings set (`--permission-mode manual`), and with `--permission-prompt-tool mcp__noetaxis__permission_prompt`, so it asks `permission_prompt` before it uses a tool Manual mode would otherwise ask a person about.
The daemon decides each request by the tool's name and the workspace's approval policy: a tool on the workspace's Claude Code allow list is allowed at once, with no approval; any other waits for a person's approval, from anyone attached, the local owner or an enrolled device, or for the approval timeout, which denies.
The answer is `{"behavior": "allow", "updatedInput": <INPUT>}` with the input Claude Code gave, or `{"behavior": "deny", "message": <WHY>}`; it is a denial for every error, never a tool error and never an allow.
The request, the approval and the outcome are in the block's transcript and events for every attached client.
An administrator sets the allow list on the daemon's machine with `noetaxisd workspace approvals set <WORKSPACE_ID> --allow-tool <NAME>`, repeated for each tool; no tool and no request of the session protocol changes it.
Claude Code waits for `permission_prompt` within its own MCP timeouts, which the daemon does not set: by default it may abort a call of a stdio server that answered nothing for 30 minutes (`CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`), so an approval timeout above that may outlast its wait, and the approval then stays pending with no call waiting for it ([ADR 0041](../decisions/0041-claude-code-adapter.md), "The approval timeout and Claude Code's MCP timeouts").

The queries `execute_query` runs for such a server name the block: the daemon records it as the `origin_block_id` of the artifact's provenance, which `noetaxis daemon artifact show` prints as `origin_block=<BLOCK_ID>` and the artifact's `artifact.created` event carries.

## Errors

Every failure of a declared tool is a tool result with `isError: true`, not a JSON-RPC error, so the agent sees the reason.
Its structured content, and the JSON text of its one text content, is one object with one field, `error`, holding exactly `code` and `message`:

<!-- example-error -->
```json
{
  "error": {
    "code": "unknown_source",
    "message": "no source of the workspace ws_01jfz8m7r1n5c2h3k4p5q6r7s8 has the ID src_01jfz8m7r1n5c2h3k4p5q6r7sb"
  }
}
```

`code` is stable and meant for a program; `message` is for a person and is never parsed.
No message holds a token, a device secret or a password.

| Code | When |
| --- | --- |
| `unknown_source` | No source of the bound workspace has the ID: no source has it, or a source of another workspace has it, which is answered the same way. |
| `unknown_artifact` | `inspect_artifact` found no artifact of the bound workspace with the ID: no artifact has it, it was deleted, or an artifact of another workspace has it, which is answered the same way. |
| `policy_denied` | The workspace's query policy does not allow `execute_query` on the source; nothing was recorded. |
| `read_only` | The statement of `execute_query` would write, or is several statements; the query failed and kept nothing, and the source is unchanged. |
| `statement_timeout` | The statement of `execute_query` ran past the query policy's timeout; the query failed and kept nothing. |
| `query_failed` | The source or its engine refused or failed the statement of `execute_query`, for example a syntax error. |
| `quota_exceeded` | Keeping the result of `execute_query` would take the workspace past its storage quota; the query failed and kept nothing. |
| `idempotency_key_reused` | The `idempotency_key` of `execute_query` or `propose_semantic_correction` was used before with other arguments, or by another principal. |
| `session_closed` | The bound session was closed after the server started, so it takes no query and no proposal. |
| `unknown_relationship` | The graph of the source of `propose_semantic_correction` holds no relationship with the key; nothing was recorded. |
| `source_not_discovered` | The source was never discovered, so the daemon has no graph of it to read. |
| `source_unavailable` | The daemon cannot open the source, for example a file that is gone. |
| `secret_unavailable` | The daemon cannot read the password the source's credential reference names. |
| `invalid_request` | The daemon refused the request, for example a `limit` of 0 or an empty statement. |
| `internal` | The daemon or the server failed in a way that is a bug, for example a result the server cannot write. |
| `daemon_unreachable` | The daemon could not be found, reached or understood, for example because it stopped. |
| `invalid_arguments` | The arguments do not fit the tool's input schema, for example a missing required property or one it does not name. |
| `unknown_table` | `describe_table` found no table of that name. |
| `ambiguous_table` | `describe_table` found tables of that name in several schemas and no `schema` was given. |
| `result_too_large` | The result's fields alone, without any item, exceed the bytes cap. |
| `query_still_running` | The query of `execute_query` did not end within 60 seconds; it keeps running, and a call with the same key and arguments waits for it again. |
| `query_not_completed` | The query of `execute_query` ended without a result: it was cancelled, or interrupted because the daemon stopped. |
| `approval_still_pending` | The approval of `propose_semantic_correction` was still pending past the server's wait, the approval's own timeout and 5 seconds; it stays pending, and a call with the same key and arguments waits for it again. |
| `result_unreadable` | The rows of the artifact cannot be written as JSON, for example a column of a type the server does not know. |

The daemon's other error codes of [session protocol version 1](../protocol/v1.md) keep their wire spelling as `code` when the daemon answers one.

### What stays a JSON-RPC error

A JSON-RPC error is left for what is not a call of a declared tool:

- a call naming a tool the server does not declare, `permission_prompt` on a server bound to no Agent block included, answered with the code `-32602` (invalid params) and the tool's name;
- a request that is not valid JSON-RPC or not a valid MCP request;
- a protocol revision the server cannot agree to;
- a method the server does not implement, such as the resources and prompts methods, answered as method not found.

## Identity

The identity of an MCP connection is the principal the daemon authenticates on each request, the local owner of the token or the enrolled device, together with the bound workspace and session.
The client name the agent reports in the MCP handshake is a label only.
A client of the stateless 2026-07-28 protocol version, such as Claude Code 2.1.353, sends no initialize handshake and reports its name and version in the `_meta` of each request instead, and the server takes the label from there.
`execute_query` and `propose_semantic_correction` are the tools that record something, and the daemon attributes what they record: the SQL block, the query, every event of the query, the artifact and the Table block, and the approval of a proposal as its requester, carry an attribution with the principal, `local_owner` or the device's `dev_` ID, the workspace and the session, and the reported label, marked as reported by the client.
The server passes the label on only when the protocol takes it, a name of 1 to 128 bytes and a version of at most 128 bytes without a control character, and leaves it out otherwise.
`noetaxis daemon follow` prints the attribution on the event lines of the query, and `noetaxis daemon artifact show` on the artifact's `agent` line, for a local client and an enrolled device alike.

## How these documents are checked

Each JSON block of these documents follows a marker comment that says what it is:

- `<!-- schema: TOOL -->`: the exact input schema the server declares for the tool `TOOL`;
- `<!-- example-call: TOOL -->`: the `params` of a `tools/call` request, the tool's `name` and its `arguments`;
- `<!-- example-result: TOOL -->`: the structured content of a successful result of that tool, with `truncated`, or for `permission_prompt` the JSON of its one text content, with `behavior`;
- `<!-- example-error -->`: the structured content of a failed tool call, of which there may be several;
- `<!-- example-config -->`: an agent's MCP server configuration.

The test `crates/noetaxis-cli/tests/daemon_mcp_docs.rs` starts a real `noetaxisd`, whose Claude Code is the fake executable of the daemon's tests, creates an Agent block, launches `noetaxis mcp` bound to it and takes the tools from the server's own `tools/list`, checking that a server bound to no Agent block lists the same tools but `permission_prompt`.
It fails when a declared tool has no documented schema or no example call, when an example names a tool the server does not declare, when a documented schema is not equal to the declared one, or when an example call's arguments do not validate against the declared schema.
It also runs every example call, in order, against the committed fixtures and checks that the documented result has the fields of the real answer, the artifact of the `inspect_artifact` example being the one the `execute_query` example created and the approval of the `propose_semantic_correction` example being approved by a second client while the call waits, the `Read` example of `permission_prompt` being on the allow list and the approval of its `Bash` example being denied by a second client; it checks the flags of the table above against `noetaxis mcp --help`, the error codes against real failures, the policy defaults against `noetaxisd workspace policy show`, and the documented policy denial against a real one.
Run it alone with `cargo build --workspace` and then `cargo test --workspace --test daemon_mcp_docs`.
