# Operator guide

This guide runs the noetaxis daemon, `noetaxisd`, on one machine and works with it through the `noetaxis daemon` client, locally and from an enrolled device.
It goes in the order an operator needs it: build, choose a state directory, start, work, enroll a device, point an agent at the MCP server, back up, stop and restart.
Each command below takes its subcommands and flags from the `--help` of its binary, and `noetaxisd --help`, `noetaxisd run --help` and `noetaxis daemon --help` say more than this guide does.
IDs in angle brackets, such as `<WORKSPACE_ID>`, stand for the IDs your daemon prints.
The wire protocol is specified in [the protocol specification](../protocol/v1.md), and what the daemon defends against is in [the threat model](../security/threat-model.md).

## Build

```bash
cargo build --release -p noetaxis-daemon -p noetaxis-cli
```

This builds the daemon as `target/release/noetaxisd` and the client as `target/release/noetaxis`.
The commands below call them by those paths.

## Choose a state directory

The state directory holds everything the daemon keeps: the workspace store, the artifacts, the daemon lock, the TLS certificate of the remote listener and, with the `file` secret backend, the stored passwords.
It is chosen, first match wins, by:

1. the `--state-dir <DIR>` flag;
2. the `NOETAXIS_STATE_DIR` environment variable;
3. the platform default, `$HOME/Library/Application Support/noetaxis` on macOS, and `$XDG_STATE_HOME/noetaxis`, else `$HOME/.local/state/noetaxis`, on Linux.

`noetaxisd state-dir` prints the directory these rules choose, without creating it:

```bash
target/release/noetaxisd state-dir
```

```text
/Users/<USER>/Library/Application Support/noetaxis
```

The daemon creates the directory owner-only (mode 0700) and every file in it 0600.
Being able to read it is the credential of a local client, so keep it on a local filesystem and owned by the user who runs the daemon.
The client finds the daemon through the same directory: `noetaxis daemon --state-dir <STATE_DIR>` reads the `listen-address` and `local-token` files the running daemon writes there.
The examples below pass `--state-dir` every time; exporting `NOETAXIS_STATE_DIR` once does the same.

## Start the daemon

```bash
target/release/noetaxisd --state-dir <STATE_DIR> run
```

`run` stays in the foreground and prints its readiness line on stdout once it serves local clients:

```text
noetaxisd ready listen=127.0.0.1:<PORT> state-dir=<STATE_DIR>
```

Leave it running, and give the client commands below in another terminal.
The local listener is on a loopback address only, on a port the operating system chooses unless `--listen 127.0.0.1:<PORT>` fixes it.
Only one daemon runs on a state directory; a second one stops at once with `error: another noetaxisd holds the state directory <STATE_DIR>`.

To let devices on other machines in, add a remote listener:

```bash
target/release/noetaxisd --state-dir <STATE_DIR> run --remote-listen 0.0.0.0:7443
```

The daemon then prints one more line, right before the readiness line:

```text
noetaxisd remote listen=0.0.0.0:7443 fingerprint=<FINGERPRINT>
noetaxisd ready listen=127.0.0.1:<PORT> state-dir=<STATE_DIR>
```

Every connection on the remote listener speaks TLS with the daemon's self-signed certificate, and every request but the negotiation and the enrollment needs an enrolled device's credential.
The fingerprint is the SHA-256 digest of that certificate, which enrolled devices pin; it stays the same across restarts, because the certificate and its key live in the state directory.
An enrolled device keeps the address it enrolled with, so give `--remote-listen` a fixed port: with port 0 the port changes on every start, and each device then needs `--address` to find it.

### Secret backend

The daemon keeps a source password it is given in a secret backend, chosen with `--secret-backend <BACKEND>`, else the `NOETAXIS_SECRET_BACKEND` environment variable:

- `keychain`, the macOS Keychain, is the default on macOS and the only backend that encrypts a password at rest.
- `file` keeps each password in an owner-only file in the `secrets/` directory of the state directory, and is the default everywhere else.
  It needs no desktop keyring but protects a password by file permissions alone.

```bash
target/release/noetaxisd --state-dir <STATE_DIR> run --secret-backend file
```

A source can also name where the daemon reads its password each time it connects instead of handing it over: `noetaxis daemon source register` takes `--password-env <VAR>`, a variable of the daemon's environment, or `--password-file <PATH>`, an owner-only file.
[ADR 0021](../decisions/0021-credentials-and-secret-storage.md) records the backends and what each one protects.

### Logs

The daemon logs on stderr, one JSON object per line, with every secret it holds redacted.
At the default level, `warn`, a run that hits no warning writes nothing there; `--log-level info` shows each start and stop step.

## Work with a workspace

Each `noetaxis daemon` command below is one client invocation against the running daemon.
A command that changes something first prints the idempotency key it generated and sent, then its result:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> workspace create demo
```

```text
idempotency-key <KEY>
ok <WORKSPACE_ID> seq=1
```

Sending the same command again with `--idempotency-key <KEY>` returns the first result instead of changing anything again, also after the daemon restarted.
A command given `--idempotency-key` prints no `idempotency-key` line, only its result:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> workspace create demo --idempotency-key <KEY>
```

```text
ok <WORKSPACE_ID> seq=1
```

Create a session in the workspace, and register a data source, here a CSV file of the repository:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> session create <WORKSPACE_ID>
target/release/noetaxis daemon --state-dir <STATE_DIR> source register <WORKSPACE_ID> users fixtures/data/users.csv
```

```text
idempotency-key <KEY>
ok <SESSION_ID> seq=2
idempotency-key <KEY>
ok <SOURCE_ID> seq=3
source <SOURCE_ID> csv name=users location=<ABSOLUTE_PATH>/fixtures/data/users.csv
```

A source is a SQLite or DuckDB database file, a CSV, Parquet or JSON file or directory, or a PostgreSQL URL.
The daemon opens it read-only, and keeps a PostgreSQL URL without its password, which it moves to the secret backend.

Create an SQL block on the source in the session, run it as a query and show the query:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> block create-sql <SESSION_ID> --source <SOURCE_ID> --sql 'SELECT plan, COUNT(*) AS users FROM users GROUP BY plan ORDER BY plan'
target/release/noetaxis daemon --state-dir <STATE_DIR> query run <BLOCK_ID>
target/release/noetaxis daemon --state-dir <STATE_DIR> query show <QUERY_ID>
```

```text
idempotency-key <KEY>
ok <BLOCK_ID> seq=4
idempotency-key <KEY>
ok <QUERY_ID> seq=5
query <QUERY_ID> completed block=<BLOCK_ID> source=<SOURCE_ID> engine=duckdb artifact=<ARTIFACT_ID> table_block=<TABLE_BLOCK_ID>
```

A query goes from `queued` to `running` and ends `completed`, `failed`, `cancelled` or `interrupted`; `query show` prints its current state, so run it again until the query has ended.
A completed query keeps its result as an artifact, read by pages:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> artifact page <ARTIFACT_ID>
```

```text
plan	users
'free'	2
'paid'	3
```

`--offset <N>` and `--limit <N>` choose the page.

A snapshot prints the whole workspace as it stands at one sequence number, and `follow` prints its events from a cursor, the retained ones first and then each new one as it commits, until the daemon closes the stream:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> snapshot <WORKSPACE_ID>
target/release/noetaxis daemon --state-dir <STATE_DIR> follow <WORKSPACE_ID> --after 0
```

```text
snapshot <WORKSPACE_ID> seq=9
workspace <WORKSPACE_ID> seq=9 name=demo
session <SESSION_ID> open
...
following <WORKSPACE_ID> after=0 latest_seq=9
event 1 workspace.created <WORKSPACE_ID>
event 2 session.created <SESSION_ID>
...
```

`--after 0` replays every retained event; `follow --after <SEQ>` with the sequence number of a snapshot continues from it with no gap.

## Enroll a device

A device is another machine that reaches the daemon on its remote listener.
On the daemon's machine, issue a single-use enrollment token:

```bash
target/release/noetaxisd --state-dir <STATE_DIR> device token
```

It prints one line on stdout, the enrollment payload `noetaxis-enroll/1/<TOKEN>/<FINGERPRINT>[/<HOST:PORT>]`:

```text
noetaxis-enroll/1/<TOKEN>/<FINGERPRINT>
```

The line holds the token, the certificate fingerprint and, when the remote listener has a host another machine can reach, its address.
A listener on an unspecified address, such as `0.0.0.0:7443`, names no such host, so the line leaves the address out and a note on stderr says so:

```text
note: the remote listener listens on 0.0.0.0:7443, which names no host another machine can reach, so the payload names no address; enroll with noetaxis daemon enroll --address <HOST>:7443 and a host of this machine the device reaches
```

The token is valid for 10 minutes unless `--ttl` sets another lifetime, at most `24h`, and it enrolls one device.
Hand the line over like a password.

On the device, enroll with the line and the path of a new credential file, adding `--address` with a host of the daemon's machine when the line names no address:

```bash
target/release/noetaxis daemon --device <DEVICE_FILE> --address <HOST>:7443 enroll --name laptop 'noetaxis-enroll/1/<TOKEN>/<FINGERPRINT>'
```

```text
ok <DEVICE_ID>
```

`enroll` connects over TLS, accepts the daemon only if its certificate has the fingerprint of the line, and writes the device ID, its secret, the address and the fingerprint to the credential file with mode 0600; it never prints the secret.
From then on, every `noetaxis daemon` command with `--device <DEVICE_FILE>`, or with the `NOETAXIS_DEVICE` environment variable naming the file, reaches the daemon as that device:

```bash
target/release/noetaxis daemon --device <DEVICE_FILE> workspace list
target/release/noetaxis daemon --device <DEVICE_FILE> artifact page <ARTIFACT_ID>
```

```text
workspace <WORKSPACE_ID> seq=9 name=demo
plan	users
'free'	2
'paid'	3
```

`--address <HOST:PORT>` overrides the address of the credential file.
A device works on workspaces, sessions, sources, queries and artifacts and follows events as a local client does, but cannot list, revoke or enroll devices.
It also cannot register a source with `--password-env` or `--password-file`, which would make the daemon read its own environment or files, and gives a PostgreSQL password in the URL instead.

On the daemon's machine, list the devices and revoke one:

```bash
target/release/noetaxisd --state-dir <STATE_DIR> device list
target/release/noetaxisd --state-dir <STATE_DIR> device revoke <DEVICE_ID>
```

```text
device <DEVICE_ID> enrolled=<MS> revoked=- name=laptop
ok <DEVICE_ID>
```

The times are Unix milliseconds, and `revoked=-` means the device may connect.
A running daemon closes the revoked device's event streams, and its next request is refused:

```text
error: device_revoked: device <DEVICE_ID> was revoked
```

[ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md) records the remote transport and the device authentication.

## Point an agent at the MCP server

`noetaxis mcp` is a Model Context Protocol server over stdio that an agent launches as a child process.
It gives the agent read-only discovery tools over the sources of one workspace, through the running daemon; nothing it does runs a query or changes the workspace, and it records no event.
[docs/mcp/README.md](../mcp/README.md) documents its flags, results, caps and errors, and [docs/mcp/tools.md](../mcp/tools.md) each tool.

The tools answer from what discovery recorded, so discover each source the agent should see, and create the session the server is bound to:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> source discover <SOURCE_ID>
target/release/noetaxis daemon --state-dir <STATE_DIR> session create <WORKSPACE_ID>
```

```text
idempotency-key <KEY>
ok <SOURCE_ID> seq=<N> revision=<R> tables=<T> relationships=<K>
idempotency-key <KEY>
ok <SESSION_ID> seq=<N>
```

A source that was never discovered answers every tool but `list_sources` and `validate_sql` with the tool error `source_not_discovered`.

The agent starts the server itself, so the server is configured, not run.
Write the agent's MCP configuration into a file of its own, anywhere, rather than into the agent's global or project configuration, and give the absolute paths of the binary and the state directory, since the agent may start the server from another working directory:

```json
{
  "mcpServers": {
    "noetaxis": {
      "command": "<REPOSITORY>/target/release/noetaxis",
      "args": [
        "mcp",
        "--state-dir",
        "<STATE_DIR>",
        "--workspace",
        "<WORKSPACE_ID>",
        "--session",
        "<SESSION_ID>"
      ]
    }
  }
}
```

An agent that reads its MCP servers from a file named on its command line then uses the server for that run only; Claude Code does so with `claude --mcp-config <FILE>`, and `--strict-mcp-config` makes it use only the servers of that file.
Nothing in the agent's own configuration, or in your shell's, changes, so removing the file removes the server.
On an enrolled device, put `--device` and the credential file's path in `args` instead of `--state-dir`: the server then reaches the daemon's remote listener as that device, and a revoked device gets no answer.

To try the server by hand, start it with the same arguments; it waits for MCP messages on stdin and exits with status 0 when stdin closes.
A workspace or session that is not open, or a daemon it cannot reach, is one line on stderr and exit status 1 before it reads anything:

```bash
target/release/noetaxis mcp --state-dir <STATE_DIR> --workspace <WORKSPACE_ID> --session <SESSION_ID> </dev/null
```

Each tool call opens its own connection to the daemon, so after a restart of the daemon on the same state directory the next call succeeds without restarting the agent; a call made while the daemon is down is the tool error `daemon_unreachable`.
The server's identity toward the daemon is that of the local token's owner or of the enrolled device, with the bound workspace and session, never the name the agent reports ([ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md)); [ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md) records why it serves stdio and not Streamable HTTP.

## Back up, export and restore

Backup and export work while a daemon runs on the state directory and commits; restore fills a new state directory.

### Backup of the store

```bash
target/release/noetaxisd --state-dir <STATE_DIR> backup <DEST>
```

```text
ok <DEST>
```

`<DEST>` is a new file, created with mode 0600, that holds a consistent copy of the store, the records of workspaces, sessions, blocks, sources, queries, artifacts, devices and events, but not the artifact files.
Copied as `store.sqlite3` into an empty state directory, it is a store again, which `noetaxisd workspace list` and the other administrative commands read.
`noetaxisd run` refuses to start on it while it records an artifact, because the artifact's file is missing:

```text
error: artifact <ARTIFACT_ID> records the file artifacts/<QUERY_ID>.arrow, which is missing
```

To move a state directory with its artifacts, use the export below.
[ADR 0017](../decisions/0017-workspace-store-and-state-directory.md) records the store and its backup.

### Export

```bash
target/release/noetaxisd --state-dir <STATE_DIR> export <DEST>
```

```text
ok <DEST>
```

`<DEST>` is a directory that must not exist or must be empty.
It receives a consistent copy of the store, `store.sqlite3`, and the file of every artifact that copy records, in `artifacts/`.
It holds nothing else: no source password or other secret, no local token, no listen address, no lock and no graph file.
A failed export leaves no partial export behind.

### Restore

```bash
target/release/noetaxisd --state-dir <NEW> restore <EXPORT>
```

```text
ok <NEW>
```

`<NEW>` is the new state directory, which must not exist or must be empty, and `<EXPORT>` the directory `export` wrote.
A daemon started on `<NEW>` serves the workspaces, sessions, events, queries and artifacts of the export with the same IDs and sequence numbers:

```bash
target/release/noetaxisd --state-dir <NEW> run
target/release/noetaxis daemon --state-dir <NEW> workspace list
```

The export carries no password, so a source whose password the exporting daemon stored needs it registered again, unless the same Keychain still holds it.
Graph files are not exported either; discover a restored source again to rebuild its graph.
[ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md) records the export and the restore.

## Stop the daemon

Send SIGTERM or SIGINT to `noetaxisd run`, such as Ctrl-C in its terminal:

```bash
kill -TERM <PID>
```

It stops gracefully and exits with status 0: it refuses new work with `shutting_down`, records every queued or running query as `interrupted`, sends each open event stream every committed event and closes it with the reason `going_away`, and removes its `listen-address`, `local-token` and `remote-address` files.
A client following the stream sees the close as one line that names where to resume:

```text
error: going_away: the daemon closed the event stream after event <SEQ>; follow again with --after <SEQ>
```

The end of its standard input does not stop it.

## What a restart recovers

Start the daemon again on the same state directory, after a graceful stop or after its process was killed, such as with `kill -9`.
Before its readiness line it:

- records every query left `queued` or `running` as `interrupted`, with one `query.interrupted` event each, and never runs it again;
- removes every file of its artifact storage that no artifact record points at.

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> query show <QUERY_ID>
```

```text
query <QUERY_ID> interrupted block=<BLOCK_ID> source=<SOURCE_ID> engine=<ENGINE>
```

To get a result of an interrupted query, run its block again, which creates a new query.
Everything committed before the stop stays: the workspaces, sessions, blocks, sources and devices with the same IDs, the artifacts of completed queries with the same rows, the retained events with the same sequence numbers, and the idempotency keys, so a retried command still returns its first result.
The local token is new on every start, and each `noetaxis daemon` invocation reads `listen-address` and `local-token` again, so local clients need nothing more; a `follow` resumes with `--after` and the last sequence number it printed.
That a committed change survives a host power loss is not verified, as [ADR 0017](../decisions/0017-workspace-store-and-state-directory.md) states.
[ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md) records the execution states, the recovery at startup and the graceful shutdown.
