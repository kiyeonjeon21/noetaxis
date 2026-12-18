# The noetaxis MCP server

`noetaxis mcp` is a Model Context Protocol server over stdio.
An external agent launches it as a child process and talks MCP to it on its stdin and stdout.
It is bound to one workspace and one open session of a running `noetaxisd`, and it offers only read-only discovery tools over the data sources of that workspace.
Nothing it does runs a query or changes a workspace, a session, a source, a block, a query, an artifact or a graph, and it records no event.

The server reaches the daemon only through the session protocol and the same client as `noetaxis daemon`, as a local client or as an enrolled device, so every tool call passes the daemon's authentication.
It is part of the `noetaxis` binary and never depends on the daemon's crate.

- [tools.md](tools.md) documents each tool: its purpose, its exact input schema, its caps, its result and an example call with its result.
- [ADR 0030](../decisions/0030-protocol-read-operations-for-discovery.md) records the protocol operations the tools use.
- [ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md) records where the server lives and its stdio transport, and why it does not serve Streamable HTTP.
- [ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md) records the identity of an MCP connection.
- [ADR 0033](../decisions/0033-mcp-read-tools-and-output-bounds.md) records the tool set, the output bounds and the error shape.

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
| `--state-dir <DIR>` | The daemon's state directory, for a local client. |
| `--address <HOST:PORT>` | The daemon's address, instead of the one in the `listen-address` file or in the device credential file. |
| `--token-file <FILE>` | The file that holds the local token, instead of the `local-token` file of the state directory. |
| `--device <FILE>` | The credential file of this machine as an enrolled device; it conflicts with `--state-dir` and `--token-file`. |
| `--max-items <N>` | The items cap of every result, from 1 to 200; 200 by default. |
| `--max-bytes <BYTES>` | The bytes cap of every result, from 256 to 65536; 65536 by default. |

The caps flags can only lower the caps: a value above the default or below the lowest is a usage error.

### Startup, output and exit

At startup the server connects to the daemon once and checks the workspace and the session.
A daemon it cannot find or reach, a workspace the daemon does not know, a session that is not one of the workspace's sessions and a closed session are each one `error:` line on stderr and exit status 1, before the server reads stdin.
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
It holds the fields that say what it answers, such as `source_id` and `revision`, one array of items, such as `tables` or `relationships`, and the boolean `truncated`, which every successful result carries.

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

No tool returns rows in this milestone, so there is no rows cap.
An agent that sees `truncated: true` narrows its question, for example with `describe_table` for one table, or with the `table` argument of `list_relationships`; no tool pages.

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

The daemon's other error codes of [session protocol version 1](../protocol/v1.md) keep their wire spelling as `code` when the daemon answers one.

### What stays a JSON-RPC error

A JSON-RPC error is left for what is not a call of a declared tool:

- a call naming a tool the server does not declare, answered with the code `-32602` (invalid params) and the tool's name;
- a request that is not valid JSON-RPC or not a valid MCP request;
- a protocol revision the server cannot agree to;
- a method the server does not implement, such as the resources and prompts methods, answered as method not found.

## Identity

The identity of an MCP connection is the principal the daemon authenticates on each request, the local owner of the token or the enrolled device, together with the bound workspace and session.
The client name the agent reports in the MCP handshake is a label only, and no tool of this milestone records anything to attribute.

## How these documents are checked

Each JSON block of these documents follows a marker comment that says what it is:

- `<!-- schema: TOOL -->`: the exact input schema the server declares for the tool `TOOL`;
- `<!-- example-call: TOOL -->`: the `params` of a `tools/call` request, the tool's `name` and its `arguments`;
- `<!-- example-result: TOOL -->`: the structured content of a successful result of that tool;
- `<!-- example-error -->`: the structured content of a failed tool call;
- `<!-- example-config -->`: an agent's MCP server configuration.

The test `crates/noetaxis-cli/tests/daemon_mcp_docs.rs` starts a real `noetaxisd`, launches `noetaxis mcp` and takes the tools from the server's own `tools/list`.
It fails when a declared tool has no documented schema or no example call, when an example names a tool the server does not declare, when a documented schema is not equal to the declared one, or when an example call's arguments do not validate against the declared schema.
It also runs every example call against the committed fixtures and checks that the documented result has the fields of the real answer, and it checks the flags of the table above against `noetaxis mcp --help`.
Run it alone with `cargo build --workspace` and then `cargo test --workspace --test daemon_mcp_docs`.
