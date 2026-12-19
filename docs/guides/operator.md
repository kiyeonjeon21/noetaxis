# Operator guide

This guide runs the noetaxis daemon, `noetaxisd`, on one machine and works with it through the `noetaxis daemon` client, locally and from an enrolled device.
It goes in the order an operator needs it: build, choose a state directory, start, work, enroll a device, work in a Terminal block, point an agent at the MCP server, run Codex in a Terminal block, answer an agent's approvals, work with a Claude Code Agent block, back up, stop and restart.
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
device <DEVICE_ID> enrolled=<MS> revoked=- terminal_input=none name=laptop
ok <DEVICE_ID>
```

The times are Unix milliseconds, and `revoked=-` means the device may connect.
`terminal_input=` shows whether the device holds the terminal input grant, `granted` or `none`; a revoked device always shows `none`.
The name comes last, escaped, as it is the one free text of the line.
A running daemon closes the revoked device's event streams, and its next request is refused:

```text
error: device_revoked: device <DEVICE_ID> was revoked
```

### The terminal input grant

No device may write input to a terminal from another machine until an administrator grants it, and the local owner needs no grant.
Grant it to a device, and revoke the grant, on the daemon's machine:

```bash
target/release/noetaxisd --state-dir <STATE_DIR> device grant-terminal-input <DEVICE_ID>
target/release/noetaxisd --state-dir <STATE_DIR> device list
target/release/noetaxisd --state-dir <STATE_DIR> device revoke-terminal-input <DEVICE_ID>
```

```text
ok <DEVICE_ID>
device <DEVICE_ID> enrolled=<MS> revoked=- terminal_input=granted name=laptop
ok <DEVICE_ID>
```

Granting a device that holds the grant keeps its first grant and prints the same line, and revoking a grant the device does not hold changes nothing; an unknown device ID is an error with status 1.
Revoking the device takes the grant with it.
The commands work on the store, also while the daemon runs, and no request of the session protocol changes a grant.
The daemon reads the grant at every terminal request, so a grant or a revoke applies to the device's next request without a restart; "Work in a Terminal block" below shows what it allows.

[ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md) records the remote transport and the device authentication.

## Work in a Terminal block

A Terminal block is a process `noetaxisd` runs on a pseudo-terminal of its own, such as a shell, an editor or an agent's command line.
It keeps running when no client is attached, every attached client sees the same output, and a client that attaches later, on this machine or on an enrolled device, sees the exact screen it shows now, a full-screen program's included.
Its ID is the `blk_` ID of its block.
[ADR 0040](../decisions/0040-persistent-terminal-blocks.md) records how it works, and `noetaxis daemon terminal --help` lists every command and line.

### Open one

Create a terminal in an open session, with the program and its arguments after `--`:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal create <SESSION_ID> --env PATH --env HOME --rows 40 --cols 120 -- /bin/sh
```

```text
idempotency-key <KEY>
ok <TERMINAL_ID> seq=<N>
terminal <TERMINAL_ID> state=running exit=- reason=- size=40x120 output_offset=0 persisted_offset=- dropped_output_bytes=0 scrollback_rows=0 session=<SESSION_ID> command=/bin/sh
```

The program is an absolute path, or a name the daemon looks up on the `PATH` you pass with `--env`; an alias or function of your shell is not a program, so give a full-screen editor as `/usr/bin/vim`, say, even where `vim` names another one in your shell.
The process gets no variable of the daemon's environment but those you name, and `TERM=xterm-256color`, so name at least `PATH` and `HOME` for a shell.
`--env NAME` passes the daemon's own value, `--env NAME=VALUE` a value of yours; the daemon records the names, never the values.
A name a registered source reads its password from (`--password-env`) is refused with `invalid_request`, so a terminal never receives a source password from the daemon.
`--cwd <DIR>` chooses the directory it starts in, by default the home directory of the user the daemon runs as, and `--rows` and `--cols` its size, 24 by 80 by default.
A program the daemon cannot start is refused with `terminal_spawn_failed`, and nothing is recorded.

### Attach, detach and reattach

`attach` repaints your terminal with the block's current screen, then shows its output as it comes:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal attach <TERMINAL_ID>
```

When stdin and stdout are a terminal, `attach` puts it in raw mode and sends every keystroke, Ctrl-C included, to the block; Ctrl-] detaches.
Detaching, closing the window or losing the network never stops the process: it goes on, and its screen with it.
`--read-only` only watches, and `--fit` resizes the block to your terminal first.
A client that falls too far behind the output is told to take a new snapshot, which `attach` does by itself, repainting the screen with no byte lost or repeated.
If `attach` is killed and leaves your terminal in raw mode, `stty sane` or `reset` restores it.

From an enrolled device, attach with its credential file instead of `--state-dir`, and you see the same screen:

```bash
target/release/noetaxis daemon --device <DEVICE_FILE> terminal attach <TERMINAL_ID>
```

To read the screen without attaching, take a snapshot; `--styles` prints the colors and attributes, and `--scrollback <N>` up to N rows of history above the screen:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal snapshot <TERMINAL_ID>
```

```text
screen <TERMINAL_ID> state=running output_offset=<N> rows=40 cols=120 cursor=2,8 alternate=false history=0
sh-3.2$ printf "hello from the block\n"
hello from the block
sh-3.2$
```

The header is followed by every row of the screen, 40 here, the empty ones as empty lines.
`output_offset` counts the bytes the process wrote up to the screen shown; a client that follows the output from it sees every later byte exactly once.
`snapshot <WORKSPACE_ID>` lists the block as `block <TERMINAL_ID> terminal <running|exited|interrupted> version=<V>`.

### Type, resize and signal

Without attaching, `input` types text, `--escapes` turning `\r` into the Enter key, and `signal` sends `interrupt`, `terminate`, `hangup` or `kill`:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal input --escapes <TERMINAL_ID> 'ls\r'
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal resize <TERMINAL_ID> 50 160
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal signal <TERMINAL_ID> interrupt
```

```text
idempotency-key <KEY>
ok <TERMINAL_ID> written=3
ok <TERMINAL_ID> seq=<N>
terminal <TERMINAL_ID> state=running exit=- reason=- size=50x160 ...
idempotency-key <KEY>
ok <TERMINAL_ID>
terminal <TERMINAL_ID> state=running exit=- reason=- size=50x160 ...
```

Every client that may type does: no client holds the keyboard, and the daemon writes each request whole, in the order they arrive, never mixed with another's.
A terminal has one size for all its clients, the last one any client set; the process sees `SIGWINCH` and the new size, and a resize to the size it has prints `ok <TERMINAL_ID> unchanged`.
When the process ends, by itself or by a signal, `show` prints its exit status, such as `state=exited exit=code:0 reason=process_exited` or `exit=signal:15`, its last screen stays readable with `snapshot`, and input, resize and signal are refused with `terminal_not_running`; nothing starts it again, so create a new terminal to run the command again.
`noetaxis daemon follow <WORKSPACE_ID>` prints the `terminal.resized`, `terminal.exited` and `terminal.interrupted` events; no event ever holds a byte of the output or of the input.

### Input from an enrolled device

An enrolled device may show, snapshot and attach to every terminal, but it may create a terminal, type, resize or send a signal only while it holds the terminal input grant ("The terminal input grant" above):

```bash
target/release/noetaxisd --state-dir <STATE_DIR> device grant-terminal-input <DEVICE_ID>
```

Without the grant each of those is refused, and `attach` ends at the first keystroke:

```text
error: policy_denied: device <DEVICE_ID> holds no terminal input grant
```

A device that holds the grant runs programs as the daemon's user on the daemon's machine, with everything that user may read and change, the state directory included, so grant it only to a device you would trust with a shell there ([the threat model](../security/threat-model.md), "Remote command execution").

### Scrollback

Each terminal keeps at most a cap of history in bytes, 4 MiB unless `noetaxisd run --terminal-scrollback-bytes <BYTES>`, or the `NOETAXIS_TERMINAL_SCROLLBACK_BYTES` variable, sets another; `terminal create --scrollback-bytes <BYTES>` lowers it for one terminal.
The cap bounds the rows of history the daemon's emulator keeps and the output it holds in memory to replay to a client that follows from an earlier offset; older history is dropped, the newest kept.
The terminal's line tells what it holds: `dropped_output_bytes` is the output no longer held for replay and `scrollback_rows` the rows of history kept.
Its saved screen in the state directory, `terminals/<TERMINAL_ID>/screen`, stays within the cap plus 4 MiB plus 32 bytes per cell of the screen, the bound ADR 0040 states.

### What a restart does to a terminal

No terminal outlives the daemon, and nothing starts one again.
While a terminal runs, the daemon saves its screen at most every half second, and `persisted_offset` is the offset of the screen saved last.
A graceful stop kills each running terminal's process, saves its final screen and records it `interrupted` with `reason=daemon_shutdown`; after `kill -9` of the daemon, the next start records it `interrupted` with `reason=daemon_restart` and the screen it saved last, which may miss the last half second of output.

```text
terminal <TERMINAL_ID> state=interrupted exit=signal:9 reason=daemon_shutdown size=12x60 output_offset=91 persisted_offset=91 dropped_output_bytes=91 scrollback_rows=0 session=<SESSION_ID> command=/bin/sh
```

`snapshot` still prints that screen, and input, resize and signal are refused with `terminal_not_running`.
After `kill -9`, a process that ignores `SIGHUP` can outlive the daemon, and the restarted daemon does not signal it, since its process ID may belong to another process by then; find and end it yourself.

## Point an agent at the MCP server

`noetaxis mcp` is a Model Context Protocol server over stdio that an agent launches as a child process.
It gives the agent read-only discovery tools over the sources of one workspace, through the running daemon, `execute_query`, which runs a read-only query as workspace state under the workspace's query policy, and `propose_semantic_correction`, which proposes a verdict on a relationship and waits for a person's decision ("Answer an agent's approvals" below).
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

To try the server by hand, start it with the same arguments; it waits for MCP messages on stdin and exits with status 0 when stdin closes, here at once and with no output.
A workspace or session that is not open, or a daemon it cannot reach, is one line on stderr and exit status 1 before it reads anything:

```bash
target/release/noetaxis mcp --state-dir <STATE_DIR> --workspace <WORKSPACE_ID> --session <SESSION_ID> </dev/null
```

With a session the workspace does not have, the line is:

```text
error: the workspace <WORKSPACE_ID> has no session <SESSION_ID>; give an open session of it with --session
```

### Run Claude Code with the server

This was checked with Claude Code 2.1.353 (`claude --version` prints `2.1.353 (Claude Code)`).
Run it from a terminal of your own, with the file above, here headless with `-p`:

```bash
claude -p 'List the sources, then count the orders of the shop source by status.' \
  --mcp-config <FILE> --strict-mcp-config \
  --allowedTools mcp__noetaxis__list_sources,mcp__noetaxis__execute_query
```

Claude Code names the server's tools `mcp__noetaxis__<TOOL>`.
Without `-p` it asks you before it calls a tool its settings do not allow; with `-p` nobody can answer, so name the tools the run may call with `--allowedTools`, which allows them for that run only and changes no settings.
Never give it a flag that skips its permission checks.
`--no-session-persistence` keeps a `-p` run from saving its conversation, if you will not resume it.

The query is workspace state like any other, and every client sees who ran it:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> follow <WORKSPACE_ID> --after 0
```

```text
event 8 query.queued <QUERY_ID> agent=local_owner session=<SESSION_ID> client=claude-code/2.1.353
```

`agent=` is the principal the daemon authenticated, here the owner of the local token the server read, and `client=` the name and version Claude Code reported, a label only.
Claude Code 2.1.353 speaks the stateless 2026-07-28 version of MCP: it sends no initialize handshake and reports its name and version in each request, which the server reads there.

Each tool call opens its own connection to the daemon, so after a restart of the daemon on the same state directory the next call succeeds without restarting the agent; a call made while the daemon is down is the tool error `daemon_unreachable`.
The server's identity toward the daemon is that of the local token's owner or of the enrolled device, with the bound workspace and session, never the name the agent reports ([ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md)); [ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md) records why it serves stdio and not Streamable HTTP.

## Run Codex in a Terminal block

This section runs the Codex CLI in a Terminal block with `noetaxis mcp` as an MCP server for that run only, so every client sees the agent's terminal and the agent reaches the workspace through the MCP tools.
It was written from the help of the installed Codex CLI 0.177.3 (`codex --version` prints `codex-cli 0.177.3`), read with `codex --help`, `codex mcp --help` and `codex mcp list --help` on 2026-12-19; another version may differ, so read its help first.
It never adds a server with the `add` subcommand of `codex mcp`, which writes Codex's own configuration, and no step of it writes Codex's configuration; Codex itself still appends to its own log database under `~/.codex/`, as on any run.

The per-run mechanism is the `-c, --config <key=value>` option of `codex`, which its help describes as "Deprecated. Override a legacy configuration key." and documents with "Use dotted paths for nested keys. Values are parsed as TOML or, if parsing fails, as literal strings."
The help labels it deprecated and prefers "a dedicated flag or set the key in `config.toml`"; no dedicated flag for an MCP server appears in that help, and setting the key in `config.toml` would change the global configuration, so this guide uses `-c` and a later Codex may drop it.
The help's other layering option, `-p, --profile`, layers `$CODEX_HOME/<name>.config.toml`, a file in Codex's own home directory, so it is not used here.
The key names, `mcp_servers.<NAME>.command` and `mcp_servers.<NAME>.args`, are not in the help: they were confirmed with `codex mcp list -c ...` of 0.177.3, which lists the server for that one invocation, while `codex mcp get noetaxis` without the options answers `No MCP server named 'noetaxis' found.`

Discover the sources and create the session as "Point an agent at the MCP server" above says, then create the terminal, with `<CODEX>` the absolute path `command -v codex` prints:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal create <SESSION_ID> --cwd <PROJECT_DIR> --env PATH --env HOME --rows 40 --cols 120 -- \
  <CODEX> \
  -c 'mcp_servers.noetaxis.command="<REPOSITORY>/target/release/noetaxis"' \
  -c 'mcp_servers.noetaxis.args=["mcp","--state-dir","<STATE_DIR>","--workspace","<WORKSPACE_ID>","--session","<SESSION_ID>"]'
```

`--env PATH --env HOME` give Codex the daemon's values of the two variables a program started from a shell expects; the installed `codex` 0.177.3 is a script that `/usr/bin/env` starts with `node`, so it needs `PATH`.
Give the absolute paths of `noetaxis` and the state directory, since Codex starts the server from its own working directory, and name the workspace and session the agent should work in.
Then attach to the terminal, here or from an enrolled device that holds the terminal input grant, and work with Codex as in any terminal:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal attach <TERMINAL_ID>
```

To check the server before starting a session, run the same command with `mcp list` before the `-c` options instead of an interactive Codex: the terminal prints a table that lists `noetaxis` with its command and arguments, and its snapshot keeps it after the process exits.
This makes no model call and starts no session, so Codex asks no question about the directory whose answer it would record in its configuration, as an interactive start in a new directory may:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal create <SESSION_ID> --cwd <PROJECT_DIR> --env PATH --env HOME --rows 20 --cols 400 -- \
  <CODEX> mcp list \
  -c 'mcp_servers.noetaxis.command="<REPOSITORY>/target/release/noetaxis"' \
  -c 'mcp_servers.noetaxis.args=["mcp","--state-dir","<STATE_DIR>","--workspace","<WORKSPACE_ID>","--session","<SESSION_ID>"]'
target/release/noetaxis daemon --state-dir <STATE_DIR> terminal snapshot <TERMINAL_ID>
```

```text
screen <TERMINAL_ID> state=exited output_offset=<N> rows=20 cols=400 cursor=<ROW>,0 alternate=false history=0
Name      Command                             Args                                                                   Env  Cwd  Status   Auth
noetaxis  <REPOSITORY>/target/release/noetaxis  mcp --state-dir <STATE_DIR> --workspace <WORKSPACE_ID> --session <SESSION_ID>  -    -    enabled  Unsupported
```

Below it Codex prints a second table of the servers of your own configuration, and the wide `--cols` keeps the long lines from wrapping.

To confirm that the global Codex configuration is unchanged, compare its digest before and after the run and look the server up without the options:

```bash
shasum -a 256 ~/.codex/config.toml
codex mcp get noetaxis
```

The digest is the same before and after, and `codex mcp get noetaxis` answers `Error: No MCP server named 'noetaxis' found.`, unless you configured a server of that name yourself; a `CODEX_HOME` of your own moves the file there.
Ending the terminal ends the server with it, and nothing of it remains in Codex's configuration or in your shell's.

## Answer an agent's approvals

An agent's `propose_semantic_correction` proposes a verdict, `accepted` or `rejected`, on one relationship of a discovered source's graph.
The daemon records it as a pending approval, writes nothing to the graph, and the agent's tool call waits for a person's decision.
A semantic correction always needs an approval, under every setting.
[ADR 0039](../decisions/0039-policy-and-approvals.md) records the approvals and the policy behind them.

### The approval settings

Each workspace has two approval settings: the timeout, how long an approval waits before its timeout denies it, 300000 ms (5 minutes) by default, from 100 ms to one day; and the Claude Code allow list, the Claude Code tools allowed without an approval, empty by default.
Show, set and reset them on the daemon's machine, also while the daemon runs:

```bash
target/release/noetaxisd --state-dir <STATE_DIR> workspace approvals show <WORKSPACE_ID>
target/release/noetaxisd --state-dir <STATE_DIR> workspace approvals set <WORKSPACE_ID> --timeout-ms 600000 --allow-tool Read --allow-tool Grep
target/release/noetaxisd --state-dir <STATE_DIR> workspace approvals reset <WORKSPACE_ID>
```

```text
approvals <WORKSPACE_ID> origin=default timeout_ms=300000 claude_code_tools=none
approvals <WORKSPACE_ID> origin=workspace timeout_ms=600000 claude_code_tools=Read,Grep
approvals <WORKSPACE_ID> origin=default timeout_ms=300000 claude_code_tools=none
```

`set` changes the settings its flags name and keeps the other one; the `--allow-tool` flags together replace the allow list, and `--no-allowed-tools` empties it.
A value outside its bounds is refused with status 1 and changes nothing.
The next proposal takes the new timeout without a restart, and an approval already pending keeps the deadline it was requested with.
No request of the session protocol and no MCP tool changes the settings, so neither an agent nor an enrolled device can lengthen a wait or widen the allow list.
The allow list decides the tool permissions of Agent blocks ("Work with an Agent block" below).

### See what waits

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> approval list <WORKSPACE_ID> --pending
target/release/noetaxis daemon --state-dir <STATE_DIR> approval show <APPROVAL_ID>
```

```text
approval <APPROVAL_ID> state=pending action=semantic_correction source=<SOURCE_ID> key=<KEY> verdict=accepted requester=local_owner requested=<MS> expires=<MS> decided=- decided_by=- reason=<REASON>
```

Without `--pending`, `list` prints every approval of the workspace, settled ones included, in the order they were requested.
`requester` is the principal the daemon authenticated for the agent's MCP server, `local_owner` or `device:<DEVICE_ID>`, and the agent's reason comes last, escaped.
`approval watch <WORKSPACE_ID>` follows the workspace's events and prints each `approval.requested`, `approval.approved` and `approval.denied` event with its approval line, as it happens.

### Approve or deny

On the daemon's machine, as the local owner:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> approval approve <APPROVAL_ID>
```

```text
ok <APPROVAL_ID> seq=<N>
approval <APPROVAL_ID> state=approved action=semantic_correction source=<SOURCE_ID> key=<KEY> verdict=accepted requester=local_owner requested=<MS> expires=<MS> decided=<MS> decided_by=local_owner reason=<REASON>
```

On an enrolled device, with its credential file:

```bash
target/release/noetaxis daemon --device <DEVICE_FILE> approval deny <APPROVAL_ID>
```

```text
ok <APPROVAL_ID> seq=<N>
approval <APPROVAL_ID> state=denied action=semantic_correction source=<SOURCE_ID> key=<KEY> verdict=accepted requester=local_owner requested=<MS> expires=<MS> decided=<MS> decided_by=device:<DEVICE_ID> reason=<REASON>
```

The daemon records as the decider the principal it authenticated for the decision, `local_owner` or `device:<DEVICE_ID>`, never anything the request says.
An approval records the verdict in the source's graph, through the graph's one decision path, recorded by the decider and the approval, such as `local-owner via <APPROVAL_ID>` or `device:<DEVICE_ID> via <APPROVAL_ID>`; a denial changes nothing.
The agent's waiting tool call answers within a fraction of a second of the decision.
A decision is safe to send again and takes no idempotency key: the same decision on a settled approval prints `ok <APPROVAL_ID> unchanged`, and the other one is refused:

```text
error: approval_settled: approval <APPROVAL_ID> was already approved
```

An approval no one answers is denied by its timeout at its `expires` time, with `decided_by=timeout`, and the graph is unchanged; a timeout never approves.
An approve whose relationship the graph no longer holds, or whose source was removed, is refused with `unknown_relationship` or `unknown_source`, and the approval stays pending until another decision or its timeout.
A revoked device's decision is refused with `device_revoked`, and the approval stays as it was.
No tool of `noetaxis mcp` lists, shows or answers an approval, so the agent cannot settle its own proposal through the server.
An agent that runs as the same OS user as the daemon can still read the local token and run `noetaxis daemon approval approve` itself; [ADR 0039](../decisions/0039-policy-and-approvals.md) states this limit, and the decider and the events it records make such a decision visible to every client.

## Work with an Agent block

An Agent block is a Claude Code session that `noetaxisd` runs headless on its own machine, in a session: each turn starts with a user message, runs Claude Code to its result, and records its messages, tool calls and results, permission requests and their outcomes and its result in the block's transcript, which every client reads, on the daemon's machine or an enrolled device.
[ADR 0041](../decisions/0041-claude-code-adapter.md) records how the daemon runs Claude Code, and [docs/protocol/v1.md](../protocol/v1.md), "Agent blocks", the operations.

### Before you start one

Install Claude Code on the daemon's machine and log in to it as the user the daemon runs as; the daemon uses that login and never reads it.
The daemon runs `claude` from its `PATH` when each turn starts; to run another, start it with `--claude-code`, or set `NOETAXIS_CLAUDE_CODE`:

```bash
target/release/noetaxisd --state-dir <STATE_DIR> run --claude-code "$(command -v claude)"
```

Claude Code reaches the workspace through `noetaxis mcp`, which the daemon names in a configuration file of its own for each turn, bound to the block's workspace and session; the `noetaxis` beside `noetaxisd` is used, unless `--noetaxis-executable <PATH>` or `NOETAXIS_EXECUTABLE` names another.
No client chooses either executable.
Claude Code gets only the variables of the daemon's environment that `noetaxisd run --help` lists, such as `HOME` and `PATH`, so a daemon started from a shell inside another Claude Code session passes none of that session's variables on.
It runs in the directory `agents/<BLOCK_ID>` of the state directory, which the daemon creates owner-only for the block, so name in the message the absolute path of anything elsewhere it should work on.
Discover the sources Claude Code should see, as "Point an agent at the MCP server" above says.

The daemon never changes Claude Code's configuration, and Claude Code keeps reading its own settings.
The daemon starts every turn in Claude Code's Manual permission mode (`--permission-mode manual`), whatever mode those settings set, so a mode such as `auto` there does not let Claude Code run a command by itself.
The rest of those settings still decide which tools Claude Code asks about at all: a call their `permissions.allow` rules, a `PreToolUse` hook or an installed mod approve runs with no approval, so review them before you let an Agent block run.
Claude Code also runs, without asking, a command it judges to only read, such as `echo probe` in the hand run of Claude Code 2.1.353, and its `ToolSearch`, which loads the schema of an MCP tool before the first call of it.

### Set the allow list

Every tool Claude Code asks about waits for a person's approval, unless the workspace's Claude Code allow list names it, which is empty by default.
Allow, on the daemon's machine, only tools that change nothing, by the names Claude Code gives them, an MCP tool as `mcp__<SERVER>__<TOOL>`:

```bash
target/release/noetaxisd --state-dir <STATE_DIR> workspace approvals set <WORKSPACE_ID> --allow-tool Read --allow-tool Grep --allow-tool mcp__noetaxis__list_sources
```

```text
approvals <WORKSPACE_ID> origin=workspace timeout_ms=300000 claude_code_tools=Read,Grep,mcp__noetaxis__list_sources
```

The next permission request takes it, without a restart, and no client or agent can change it ("The approval settings" above).
Claude Code asks about the tools of the noetaxis server too, so a call of a tool the list names still shows in the transcript as a permission request, answered at once with `approval=-`.

### Start one

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> agent create <SESSION_ID> --message 'How many sources does this workspace have?'
```

```text
idempotency-key <KEY>
ok <BLOCK_ID> seq=<N> state=running
```

Follow its transcript while the turn runs; the command ends when the turn does:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> agent transcript --follow <BLOCK_ID>
```

```text
item 1 user_message sender=local_owner truncated=false text=How many sources does this workspace have?
item 2 progress truncated=false text=session started
item 3 tool_call tool_use=<TOOL_USE_ID> tool=ToolSearch truncated=false input={"query":"select:mcp__noetaxis__list_sources"}
item 4 tool_result tool_use=<TOOL_USE_ID> is_error=false truncated=false content=[tool_reference]
item 5 tool_call tool_use=<TOOL_USE_ID> tool=mcp__noetaxis__list_sources truncated=false input={}
item 6 permission_request tool_use=<TOOL_USE_ID> tool=mcp__noetaxis__list_sources approval=- truncated=false input={}
item 7 permission_outcome tool_use=<TOOL_USE_ID> outcome=allow approval=- decided_by=-
item 8 tool_result tool_use=<TOOL_USE_ID> is_error=false truncated=false content=<RESULT>
item 9 assistant_message truncated=false text=There are 2 sources: shop (PostgreSQL) and users (CSV).
item 10 turn_result outcome=success duration_ms=<MS> truncated=false text=There are 2 sources: shop (PostgreSQL) and users (CSV).
```

Items 6 and 7 are the permission request of `mcp__noetaxis__list_sources`, which the allow list above names; Claude Code may also write `progress` items, such as `text=thinking_tokens`, and an `assistant_message` before a tool call.
`truncated=true` marks a text the daemon cut to its cap.
`agent show` prints the block:

```text
agent <BLOCK_ID> state=idle reason=turn_completed claude_code_session=<CLAUDE_CODE_SESSION_ID> transcript_len=10 session=<SESSION_ID> last_turn=success duration_ms=<MS> truncated=false result=There are 2 sources: shop (PostgreSQL) and users (CSV).
```

Send the next message once the turn ended; it continues the same Claude Code session:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> agent send <BLOCK_ID> --message 'Count the orders of the shop source by status.'
```

A message while a turn runs is refused, and nothing is recorded:

```text
error: agent_block_busy: Agent block <BLOCK_ID> runs a turn; send the message when it ends
```

A Claude Code the daemon cannot find or start is refused with `agent_spawn_failed`, and nothing is recorded.
The query Claude Code runs through the MCP server names the block, which `noetaxis daemon artifact show` prints as `origin_block=<BLOCK_ID>` on its `provenance` line.

### Answer its tool permissions from a device

When Claude Code asks about a tool the allow list does not name, the transcript records the request with its approval, and the approval waits for anyone attached, on the daemon's machine or an enrolled device:

```text
item <N> permission_request tool_use=<TOOL_USE_ID> tool=Bash approval=<APPROVAL_ID> truncated=false input={"command":"mkdir out","description":"Create the out directory"}
```

```bash
target/release/noetaxis daemon --device <DEVICE_FILE> approval list <WORKSPACE_ID> --pending
target/release/noetaxis daemon --device <DEVICE_FILE> approval approve <APPROVAL_ID>
```

```text
approval <APPROVAL_ID> state=pending action=claude_code_tool block=<BLOCK_ID> tool=Bash input_truncated=false requester=local_owner requested=<MS> expires=<MS> decided=- decided_by=- input={"command":"mkdir out","description":"Create the out directory"}
ok <APPROVAL_ID> seq=<N>
approval <APPROVAL_ID> state=approved action=claude_code_tool block=<BLOCK_ID> tool=Bash input_truncated=false requester=local_owner requested=<MS> expires=<MS> decided=<MS> decided_by=device:<DEVICE_ID> input={"command":"mkdir out","description":"Create the out directory"}
```

Claude Code runs the tool only after an approval; `approval deny` or the timeout makes it go without, and the transcript records the outcome with its decider, such as `item <N> permission_outcome tool_use=<TOOL_USE_ID> outcome=allow approval=<APPROVAL_ID> decided_by=device:<DEVICE_ID>`.
A denied tool's result is the error `approval <APPROVAL_ID> was denied`, which Claude Code reads and goes on from.
`approval watch <WORKSPACE_ID>` prints each request as it comes.
Read the input before you approve: it is what Claude Code will run.
An input longer than 16384 bytes is shown cut, with `input_truncated=true`, while an approval lets Claude Code run the whole of it.
Keep the approval timeout at 30 minutes or less: by default Claude Code may stop waiting for an MCP tool, the permission tool included, that answered nothing for 30 minutes (`CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`), and an approval after that reaches no waiting call ([ADR 0041](../decisions/0041-claude-code-adapter.md)).

### Continue from an enrolled device

An enrolled device creates, sends to, resumes, shows and reads Agent blocks with the same commands and `--device`, and the transcript records it as the sender:

```bash
target/release/noetaxis daemon --device <DEVICE_FILE> agent send <BLOCK_ID> --message 'Summarize what you found.'
```

```text
item <N> user_message sender=device:<DEVICE_ID> truncated=false text=Summarize what you found.
```

A device needs no grant for this, and it may also approve the permission requests its messages cause, so through Claude Code it can run programs on the daemon's machine as the daemon's user; enroll only devices you trust as much as that user ([threat model](../security/threat-model.md), "Device messages as execution reach").

### What a stop does to an Agent block

Nothing starts a Claude Code again by itself.
A graceful stop kills the Claude Code of every running block and records it `interrupted` with `reason=daemon_shutdown`; after `kill -9` of the daemon, the next start records it `interrupted` with `reason=daemon_restart`.
`kill -9` leaves no daemon to kill the Claude Code of a running turn: its permission tool can no longer reach the daemon and denies, and Claude Code ends by itself, which took under 15 seconds in the hand run; until then it may still run a tool it asks no one about.
A permission request that was pending stays pending across the restart, and approving it afterwards records the outcome in the transcript but reaches no Claude Code, as none waits for it any more.
The block keeps its whole transcript and its Claude Code session; continue it with a resume, which sends `Continue from where you stopped.` unless you give `--message`, or with a message:

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> agent resume <BLOCK_ID>
```

```text
idempotency-key <KEY>
ok <BLOCK_ID> seq=<N> state=running
```

A block whose turn ended `failed`, with `reason=process_failed`, takes a resume the same way.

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

It stops gracefully and exits with status 0: it refuses new work with `shutting_down`, records every queued or running query as `interrupted`, kills the process of every running terminal and records the terminal `interrupted` with its final screen, kills the Claude Code of every running Agent block and records the block `interrupted`, leaves every pending approval pending, neither approved nor denied, sends each open event stream every committed event and closes it with the reason `going_away`, and removes its `listen-address`, `local-token` and `remote-address` files.
A client following the stream sees the close as one line that names where to resume:

```text
error: going_away: the daemon closed the event stream after event <SEQ>; follow again with --after <SEQ>
```

The end of its standard input does not stop it.

## What a restart recovers

Start the daemon again on the same state directory, after a graceful stop or after its process was killed, such as with `kill -9`.
Before its readiness line it:

- records every query left `queued` or `running` as `interrupted`, with one `query.interrupted` event each, and never runs it again;
- denies, by its timeout, every pending approval whose `expires` time passed while no daemon ran, with `decided_by=timeout` and one `approval.denied` event each, and leaves the graph unchanged;
- records every terminal a killed daemon left `running` as `interrupted`, with `reason=daemon_restart`, one `terminal.interrupted` event each and the screen it saved last, and starts no process for it;
- records every Agent block a killed daemon left `running` as `interrupted`, with `reason=daemon_restart` and one `agent.interrupted` event each, keeps its transcript, starts no Claude Code for it and removes the MCP configuration files of the turns it left;
- removes every file of its artifact storage that no artifact record points at, and every file of `terminals/` that no terminal names.

```bash
target/release/noetaxis daemon --state-dir <STATE_DIR> query show <QUERY_ID>
```

```text
query <QUERY_ID> interrupted block=<BLOCK_ID> source=<SOURCE_ID> engine=<ENGINE>
```

To get a result of an interrupted query, run its block again, which creates a new query.
Every other pending approval stays pending and can be approved or denied until its original `expires` time, when its timeout denies it as before.
An agent whose `propose_semantic_correction` call ended with `daemon_unreachable` while the daemon was down calls it again with the same idempotency key and arguments and waits for the same approval.
No restart approves an approval: only an `approve` does.
Everything committed before the stop stays: the workspaces, sessions, blocks, sources and devices with the same IDs, the settled approvals with their decision, decider and times, the artifacts of completed queries with the same rows, the retained events with the same sequence numbers, and the idempotency keys, so a retried command still returns its first result.
The local token is new on every start, and each `noetaxis daemon` invocation reads `listen-address` and `local-token` again, so local clients need nothing more; a `follow` resumes with `--after` and the last sequence number it printed.
That a committed change survives a host power loss is not verified, as [ADR 0017](../decisions/0017-workspace-store-and-state-directory.md) states.
[ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md) records the execution states, the recovery at startup and the graceful shutdown.
