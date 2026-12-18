# ADR 0031: MCP server placement and transport

Status: Accepted (2026-12-18)

## Context

Phase 5 of [master-prompt.md](../master-prompt.md) section 27 adds MCP capabilities, and section 18 lists an MCP server among the integration strategies for external agents.
[ADR 0027](0027-phase-5-crate-boundary.md) placed the MCP server in a module `mcp` of `noetaxis-cli`, run as a subcommand of `noetaxis`, reaching the daemon only through `noetaxis-protocol` and the CLI's client, and left the subcommand, the transport and the SDK to the milestone that builds it.
This is that milestone: an external agent launches the server, bound to one workspace and one session of a running `noetaxisd`, and calls read-only discovery tools ([ADR 0033](0033-mcp-read-tools-and-output-bounds.md)).
Every operation those tools need is an operation of session protocol version 1 ([ADR 0030](0030-protocol-read-operations-for-discovery.md)).

An MCP server speaks JSON-RPC to its client over a transport.
The two transports the MCP Rust SDK `rmcp` offers a server are stdio and Streamable HTTP ([technology-evaluation.md](../architecture/technology-evaluation.md), section 7; section 14 records what was verified of the pinned version).
The daemon already has two listeners with their authentication: the loopback listener with the local token ([ADR 0019](0019-local-transport-and-local-authentication.md)) and the remote TLS listener with device credentials ([ADR 0025](0025-remote-transport-and-device-authentication.md)).

## Alternatives

### Placement

- **The module `mcp` of `noetaxis-cli`, as ADR 0027 decided.**
  It reuses the CLI's client, its `Target` flags, its `Endpoint` lookup of the state directory and the device credential, and its pinned TLS, unchanged.
  This is the chosen option.
- **Inside `noetaxisd`, or a crate `noetaxis-mcp`.**
  Rejected by ADR 0027, for reasons that still hold: the first would make MCP a second protocol of the daemon, and the second needs the client in a library crate first.

### Transport

- **stdio: the agent launches `noetaxis mcp` as a child process and talks to it over its stdin and stdout.**
  The process runs as the user who launched the agent, and it authenticates to the daemon with that user's local token file or device credential file, which only that user can read (ADR 0019, ADR 0025).
  No new listener exists, so nothing new can be reached from the network.
  This is the chosen option.
- **Streamable HTTP, served by `noetaxisd` or by a long-running `noetaxis mcp`.**
  It would let several agents share one server and an agent on another machine reach it.
  Rejected for now: no agent this phase supports needs it, and it would be a new listener, which needs an authentication rule of its own before it can exist.
  That rule, which a later record adopting Streamable HTTP must meet and test, is: every HTTP request, the first one included, carries a credential the daemon checks before any MCP message is read, the local token on a loopback listener or a device credential over the pinned TLS of the remote listener, and a request without a valid one is refused with HTTP 401 and no MCP answer; the listener binds a loopback address unless it is served over that TLS with device authentication, so it never listens unauthenticated on a non-loopback address; and it checks the `Origin` header of each request, refusing an origin it does not expect, so a web page in a local browser cannot reach it.
  A test of that record must show the refusal of an unauthenticated client and that no unauthenticated non-loopback listener exists.

### SDK and handler

- **`rmcp`, the official Rust SDK, pinned to one minor.**
  This is the chosen option; section 7 of technology-evaluation.md recommends it, and its pace of releases is why the requirement is `~3.16`.
- **JSON-RPC and the MCP handshake written by hand.**
  Rejected: the handshake, version negotiation and message framing are what the SDK exists for.
- **rmcp's `#[tool_router]` and `#[tool]` macros.**
  They derive each tool's input schema from a Rust type with `schemars` and dispatch by name.
  Not used, and not tried: the server implements `ServerHandler`'s `list_tools` and `call_tool` by hand.
  The input schemas are written out as JSON, so each is exactly what docs/mcp/ documents, every failure is mapped to the one error shape of ADR 0033 by code the repository owns, and no proc-macro crate is compiled and no generated code runs under the workspace's denied lints.
  So the CLI enables rmcp's `server` and `transport-io` features and not `macros`.

### The test client's transport

- **rmcp's `transport-child-process` (`TokioChildProcess`).**
  It puts the child in a new process group and kills it on drop from a task it spawns on the Tokio runtime (`src/transport/child_process.rs`, lines 68 to 78 and 302), so dropping it outside a runtime cannot kill the child, and it adds `process-wrap`.
  Rejected.
- **The test spawns `noetaxis mcp` with `std::process` and hands its stdout and stdin to rmcp's client as an async read and write pair.**
  The child is killed and reaped synchronously when the test's handle drops, and every byte of its stdout and stderr is kept for the test to check.
  This is the chosen option; the CLI's dev-dependency on rmcp enables only `client`.

## Choice

### The subcommand

`noetaxis mcp --workspace <WORKSPACE_ID> --session <SESSION_ID>` takes the connection flags of `noetaxis daemon` (`--state-dir`, `--address`, `--token-file`, `--device`, and the variables `NOETAXIS_STATE_DIR` and `NOETAXIS_DEVICE`) and two cap flags, `--max-items` and `--max-bytes`, which can only lower the caps of ADR 0033.
It reaches a local daemon with the state directory's address and local token, or, with a device credential, the remote listener over TLS pinned to the daemon's certificate, with the same client code as `noetaxis daemon`.

### Startup

At startup the server connects once, negotiates the protocol version and shows the workspace with its sessions.
A daemon it cannot find or reach, a workspace the daemon does not know, a session that is not one of the workspace's sessions and a closed session are each one `error:` line on stderr and exit status 1, before stdin is read; the line names the workspace or session and never a token.
A usage error, such as a cap above its default, is exit status 2.

### stdio

The server serves MCP with rmcp's `transport::stdio()`, Tokio's stdin and stdout (`src/transport/io.rs`, line 20).
stdout carries only MCP messages: the server writes nothing else there, and it installs no `tracing` subscriber, so rmcp's own log events are not written anywhere.
Anything the server must say outside MCP goes to stderr.
The server exits with status 0 when stdin closes.
Because a pending read of Tokio's stdin cannot be cancelled (`src/transport/io.rs`, lines 17 to 19), the server shuts its runtime down without waiting for it once the MCP service ends.

### Connections and recovery

Each tool call opens its own protocol connection, finding the daemon again from the flags, the variables and the address and token files, or the device credential file.
A stopped daemon is a tool error with the code `daemon_unreachable`, and a later call succeeds once a daemon runs again on the same state directory, even on another port with another token.

### Protocol revisions

The server keeps rmcp's default set of protocol revisions, every revision the SDK knows (`src/handler/server.rs`, lines 500 to 502; `src/model.rs`, lines 204 to 210).
rmcp's client asks for `2025-11-25`, the newest revision with an `initialize` handshake (`src/model.rs`, line 201), and the server agrees to it, as `the_server_completes_the_handshake_lists_nine_tools_and_answers_every_tool` asserts.

### What stays a JSON-RPC error

A tool call is answered with a tool result, `isError: true` for any failure, whenever it names a declared tool ([ADR 0033](0033-mcp-read-tools-and-output-bounds.md)).
A JSON-RPC error is left for what is not a call of a declared tool: a call naming a tool the server does not declare (`-32602`, invalid params, with the name), a request that is not valid JSON-RPC or not a valid MCP request, a protocol revision the server cannot agree to, and the methods the server does not implement, such as resources and prompts, which rmcp's defaults answer as method not found.

## Trade-offs

stdio gives each agent its own server process and one connection to the daemon per tool call, which costs a TCP or TLS handshake per call; in exchange a stopped or restarted daemon never leaves the server holding a dead connection.
The `noetaxis` binary carries rmcp and its dependencies, as ADR 0027 accepted.
In a workspace build, rmcp's dependency on `tracing` with its default features turns on `tracing`'s `attributes` feature, so the daemon, which pins `tracing` with `std` only, is compiled against the same `tracing` with that feature too; `cargo tree -p noetaxis-daemon -i tracing-attributes` finds no path, so the daemon's own build is unchanged.
Writing the handler by hand means a new tool is added in three places, its declaration, its call and its documentation, where the macros would derive the first from a type.

## Limitations

- Streamable HTTP is not offered, so an agent on another machine must run `noetaxis mcp` on its own machine as an enrolled device, and several agents cannot share one server.
- The binding is checked at startup only: a session closed while the server runs does not stop it, and tools keep answering about the workspace.
- Nothing limits how often an agent calls a tool; each call is one or two protocol requests, which the daemon serves as it serves any client.

## Reversibility

Adding Streamable HTTP later is additive: a new record adopting it, meeting the authentication rule above with its tests, and a transport feature of rmcp enabled for it; the tools and the error shape stay the same.
Moving the server into a crate of its own needs the client in a library crate first (ADR 0027).
Changing to rmcp's macros changes no tool's name, schema or result, so it can be done once the macros are verified under the workspace's lints.

## Evidence

- `crates/noetaxis-cli/src/mcp.rs` (the subcommand, the binding check, stdio serving and the handler) and `src/daemon_client.rs` (the shared `Target`, `Endpoint`, `Client` and the typed calls).
- `crates/noetaxis-cli/tests/daemon_mcp.rs`, against a real `noetaxisd` and the built `noetaxis mcp` driven by rmcp's client: `the_server_completes_the_handshake_lists_nine_tools_and_answers_every_tool` (handshake, revision `2025-11-25`, every stdout line a JSON-RPC message, nothing on stderr, exit status 0 when stdin closes), `daemon_errors_are_tool_errors_and_a_later_call_succeeds` (an unknown tool is a JSON-RPC error with `-32602`; a stopped daemon is `daemon_unreachable` and a restarted one answers the same server) and `a_workspace_or_session_that_is_not_open_is_refused_at_startup` (one `error:` line and status 1 for an unknown workspace, an unknown session, another workspace's session, a closed session and no daemon; status 2 for caps out of range; the flags in `--help`).
- `crates/noetaxis-cli/tests/mcp_support/mod.rs`: the child owned by the test, killed on drop, with its stdout and stderr kept.
- `crates/noetaxis-cli/tests/mcp_boundary.rs`: `the_cli_reaches_rmcp_and_never_the_daemon` and `the_core_and_the_protocol_crate_never_reach_rmcp`, from `cargo metadata --locked`; `cargo tree -p noetaxis-cli -i noetaxis-daemon --target all -e normal,build` fails with "package ID specification `noetaxis-daemon` did not match any packages", and so does `cargo tree -i rmcp` for `-p noetaxis-core` and `-p noetaxis-protocol`.
- rmcp 3.16.0 source, as section 14 of [technology-evaluation.md](../architecture/technology-evaluation.md) records with its lines.
- Compile time, measured on 2026-12-18 on an Apple M5 with 10 cores and Rust 1.100.1: after `cargo clean -p` of rmcp and the 22 packages it adds to the CLI's build, `cargo build --workspace --timings` rebuilt them, `tracing`, the CLI and the daemon in 9.2 s of wall time, of which rmcp's own crate took 4.2 s.
  The time of the CI `rust` job with the server is recorded here on its first run.
