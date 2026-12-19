# ADR 0041: The Claude Code adapter and Agent blocks

Status: Accepted (2026-12-19), amends 0035

## Context

Phase 5 asks for a structured Claude Code adapter ([master-prompt.md](../master-prompt.md), sections 12 and 27): the execution host runs Claude Code, its messages, tool calls, results, progress and session become workspace state every attached client sees, its permission requests reach the approval system, and a person continues the conversation from any device.
[ADR 0027](0027-phase-5-crate-boundary.md) put the adapter in a module of the daemon, [ADR 0039](0039-policy-and-approvals.md) built the approvals with an `ActionKind::ClaudeCodeTool` and a per-workspace Claude Code allow list that nothing enforced yet, and [ADR 0040](0040-persistent-terminal-blocks.md) set the precedent of a daemon-owned process with an allowlisted environment that a restart records `interrupted` and never starts again.

What the system already has, before this decision:

- `noetaxis mcp`, the stdio MCP server of the CLI, bound to one workspace and session ([ADR 0031](0031-mcp-server-placement-and-transport.md)), with the query tools and the correction proposal that waits for an approval ([ADR 0038](0038-mcp-query-tools.md), ADR 0039);
- the approval entity with its deny-only timeout, decided by any attached principal, the local owner or an enrolled device (ADR 0039);
- the `origin_block_id` of an artifact's provenance, always null ([ADR 0035](0035-artifact-provenance.md));
- the workspace store, whose `blocks` table cannot take a new block type (ADR 0040, "Where a terminal lives in the store").

This record decides the interface the daemon uses to run Claude Code, the flags it passes and their sources, the stream-json messages it relies on, the permission mechanism, the resume option, how many processes a block runs, the child's environment, what the adapter never does, the states and restart behavior, the bounds, which principals may drive an Agent block, how the approval timeout meets Claude Code's own MCP timeouts, how a new Claude Code version is verified, and how the protocol changes.

## Alternatives

### The interface to Claude Code

- **The interactive Claude Code in a Terminal block.**
  Rejected: its screen is a rendering, not structure, and ADR 0040 decided that terminal output never becomes a structured result.
- **The Agent SDK, a TypeScript or Python library.**
  Rejected: the daemon is Rust, and a second runtime would be a new dependency and a new process model.
- **The headless CLI, `claude -p`, with stream-json input and output, one JSON message per line.**
  This is the chosen option: every message is a line the daemon parses, and the CLI is what the user installed and logged in to.

### How many processes a block runs

- **One long-lived process per block, fed message after message on stream-json input.**
  Rejected: a process alive between turns holds a pipe the daemon must keep open, a turn's end would have to be inferred from the output, and a daemon that dies leaves it waiting on input that never comes.
- **One process per turn: the turn's message on standard input, then end of file; every later turn resumes the session in a new process.**
  This is the chosen option.

### The permission mechanism

- **A flag or permission mode that skips Claude Code's permission checks, with the daemon judging the tool calls it reads afterwards.**
  Rejected: the output reports a tool call after Claude Code made it, so nothing could stop it, and the master prompt forbids skipping the checks.
- **Claude Code's permission prompt tool, an MCP tool of the block's own MCP server that answers each permission request through the daemon.**
  This is the chosen option.

### The permission mode

- **No `--permission-mode`, so Claude Code starts in the mode of the user's settings.**
  Rejected: the capture shows that mode was `auto`, in which Claude Code accepted a Bash call by itself and never asked the permission tool, so a message from any device ran a command with no approval and no `approval.requested` record.
- **A mode that asks nobody, such as `dontAsk`.**
  Rejected: Claude Code denies every call that would prompt (https://code.claude.com/docs/en/permission-modes, "Deny tool calls that need approval with dontAsk mode"), so a person's approval could never let a tool run.
- **`--permission-mode manual`, pinned on every turn.**
  This is the chosen option: Manual mode asks before most edits, shell commands and network requests, and the permission tool is what asks.
- **Also leaving out the user's settings with `--setting-sources`, so that their `permissions.allow` rules and hooks cannot approve a tool.**
  Not chosen in this milestone: it would also drop the user's `permissions.deny` rules and settings Claude Code needs to run, such as a credential helper (`apiKeyHelper`, https://code.claude.com/docs/en/settings), and its effect on a real turn was not captured; the residual risk is under "Limitations".

### Where an Agent block lives in the store

- **A row of `blocks` with a new block type.**
  Rejected for the reason of ADR 0040: the step 1 `CHECK` of `blocks` cannot be widened.
- **Tables of its own, `agents` and `agent_transcript_items`, keyed by a `blk_` ID minted into `minted_ids`.**
  This is the chosen option, as for terminals.

### Which principals drive an Agent block

- **The local owner only.**
  Rejected: continuing a conversation from another device is the point of the milestone.
- **The local owner and devices holding the terminal input grant.**
  Rejected for this milestone: what runs on the daemon's machine is a tool call, and every tool call Claude Code asks about already needs the allow list or a person's approval, recorded with its decider; a message by itself runs nothing.
- **Every principal the listener authenticated: the local owner and every enrolled device that is not revoked.**
  This is the chosen option, with its residual risk under "Device authorization".

## Choice

### Agent blocks

An Agent block is a block of type `agent`, addressed by the `blk_` ID of its block, minted into `minted_ids` with the kind `blk`.
Migration step 10 adds `agents`, one row per block with its creator, state, state reason, Claude Code session ID, last turn result and transcript length, and `agent_transcript_items`, one row per transcript item, numbered from 1 with no gap and never changed or deleted.
It also rebuilds `approvals` so its `block_id` references the ID ledger instead of `blocks`, since an approval of a tool permission belongs to an Agent block, and gives `queries` and `artifacts` an `origin_block_id`.
`SCHEMA_VERSION` is 10.
The module documentation of `crates/noetaxis-daemon/src/store/agents.rs` specifies every write and the event it records, that of `crates/noetaxis-daemon/src/service/agents.rs` the operations and the driver of a turn, and that of `crates/noetaxis-daemon/src/agent.rs` and its four submodules the adapter.

### The executables

Which Claude Code runs is a setting of `noetaxisd run`: `--claude-code <PATH>`, else `NOETAXIS_CLAUDE_CODE`, else `claude` looked up on the daemon's `PATH` when each turn starts.
Which `noetaxis` the MCP configuration names is `--noetaxis-executable <PATH>`, else `NOETAXIS_EXECUTABLE`, else the `noetaxis` beside the running `noetaxisd`.
No protocol request chooses an executable, an argument or a variable of the child's environment.

### The verified version

The adapter was verified against Claude Code 2.1.353, the version `claude --version` printed (`2.1.353 (Claude Code)`) when the committed transcript was captured on 2026-12-18 ([the fixture README](../../crates/noetaxis-daemon/tests/fixtures/claude-code/README.md)), and when the flags below were read from `claude --help` and the refusal of stream-json output without `--verbose` was run, on 2026-12-19.

### The arguments

`agent::args::arguments` in `crates/noetaxis-daemon/src/agent/args.rs` is the one place the arguments are written, and it writes exactly these, in this order:

| Argument | Meaning | Source |
| --- | --- | --- |
| `-p` | Print mode: Claude Code runs headless, answers and exits. | `claude --help` 2.1.353: "-p, --print  Print response and exit (useful for pipes)"; https://code.claude.com/docs/en/cli-reference, `--print`, `-p`. |
| `--input-format stream-json` | The user message comes on standard input as stream-json lines. | `claude --help` 2.1.353: "--input-format <format>  Input format (only works with --print): "text" (default), or "stream-json" (realtime streaming input)". |
| `--output-format stream-json` | Claude Code writes its messages, tool calls, results and final result as one JSON object per line. | `claude --help` 2.1.353: "--output-format <format>  Output format (only works with --print): ... or "stream-json" (realtime streaming)". |
| `--verbose` | Required for stream-json output in print mode. | `claude --help` 2.1.353: "--verbose  Override the verbose setting"; executed on 2.1.353, `claude -p --input-format stream-json --output-format stream-json` without it exits 1 with `Error: When using --print, --output-format=stream-json requires --verbose`; every stream-json example of https://code.claude.com/docs/en/cli-reference passes it. |
| `--mcp-config <FILE>` | The run-local MCP configuration of the turn, a file in the daemon's state directory. | `claude --help` 2.1.353: "--mcp-config <configs...>  Load MCP servers from JSON files or strings (space-separated)". |
| `--strict-mcp-config` | Claude Code loads the MCP servers of that file and none of the user's other MCP configurations. | `claude --help` 2.1.353: "--strict-mcp-config  Only use built-in MCP servers and those from --mcp-config, ignoring all other MCP configurations"; https://code.claude.com/docs/en/cli-reference, `--strict-mcp-config`, which names `.mcp.json`, `~/.claude.json` and plugins as the configurations skipped. |
| `--permission-mode manual` | Claude Code starts the turn in Manual mode, whatever permission mode the user's settings set, so a tool call that needs approval goes to the permission tool and is not accepted by a mode such as `auto`. | `claude --help` 2.1.353: "--permission-mode <mode>  Permission mode to use for the session (choices: "acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan")"; https://code.claude.com/docs/en/cli-reference, `--permission-mode`: "Accepts `default`, ... or `manual` as an alias for `default`", "Overrides `defaultMode` from settings files"; https://code.claude.com/docs/en/permission-modes, "Which mode a session starts in", where the flag comes before every settings file, and "Tool calls denied in `claude -p` and Agent SDK runs": "Calls needing approval are denied unless you approve them with an allow rule, hook, `canUseTool` callback, or `--permission-prompt-tool`"; https://code.claude.com/docs/en/sessions, "Permission mode on resume": `claude -p --resume` starts in the mode a new `claude -p` run would, so the flag holds on a resumed turn too. |
| `--permission-prompt-tool mcp__noetaxis__permission_prompt` | Claude Code asks the permission tool of the block's Noetaxis MCP server before it uses a tool it would otherwise ask a person about. | It has no `--help` entry of its own in 2.1.353; the help of `--permission-prompts` names it ("host" (the SDK host or --permission-prompt-tool)), and https://code.claude.com/docs/en/cli-reference, `--permission-prompt-tool`, documents it: "Specify an MCP tool to handle permission prompts in non-interactive mode. Pass the full name, such as `mcp__<server>__<tool>`, of a tool on an MCP server that the run loads." |
| `--resume <SESSION_ID>`, only on a turn that resumes | Claude Code continues the session the daemon recorded from an earlier turn's output. | `claude --help` 2.1.353: "-r, --resume [value]  Resume a conversation by session ID or name, or pick from a list"; https://code.claude.com/docs/en/headless, "Use ... `--resume` with a session ID to continue a specific conversation". |

No other argument is ever passed.
The documentation and source URLs were read on 2026-12-19.
The committed capture predates `--permission-mode manual`: it ran with every other argument of the table, and no turn with the pinned mode was captured, so what the mode does rests on the help text and the documentation cited above.

### The stream-json messages relied on

The daemon writes one input line per turn, `{"type":"user","message":{"role":"user","content":[{"type":"text","text":<TEXT>}]}}` (`agent::stream::user_message_line`), and reads these output lines, each parsed on its own (`agent::stream::parse_line`):

| Line | Fields read | What the daemon records |
| --- | --- | --- |
| `system` of subtype `init` | `session_id` | The block's Claude Code session ID, and a `progress` item `session started`. |
| `system` of another subtype | `subtype` | A `progress` item with the subtype. |
| `assistant` | `message.content`, its `text` blocks and its `tool_use` blocks with `id`, `name` and `input` | An `assistant_message` item per text block and a `tool_call` item per tool use. |
| `user` | `message.content`, its `tool_result` blocks with `tool_use_id`, `is_error` and `content` | A `tool_result` item per block. |
| `result` | `subtype`, `is_error`, `result`, `errors`, `duration_ms` | The turn's result: `success` when the subtype is `success` and `is_error` is not true, else `error`. |

A line of any type that carries a `session_id` the block has not recorded records it, a field the parser does not know is ignored, and a line of another type records nothing.
The sources are the capture of 2.1.353 in `crates/noetaxis-daemon/tests/fixtures/claude-code/transcript.jsonl`, whose six lines are of the types `system` (`init`), `assistant`, `rate_limit_event`, `user`, `assistant` and `result`, and https://code.claude.com/docs/en/headless, which documents the `system/init` event as the first of the stream and says to check `is_error` before using `result`, because a failed run can still have the subtype `success`.

### The permission mechanism

The run-local MCP configuration names one stdio server, `noetaxis`, that runs `<noetaxis> mcp --state-dir <STATE_DIR> --workspace <WORKSPACE_ID> --session <SESSION_ID> --agent-block <BLOCK_ID>`.
Bound to a block, `noetaxis mcp` declares one more tool, `permission_prompt`, which `--permission-prompt-tool mcp__noetaxis__permission_prompt` names to Claude Code.
Its input is `tool_name`, `input` and `tool_use_id`, and it answers one text block holding `{"behavior":"allow","updatedInput":<INPUT>}`, the input unchanged, or `{"behavior":"deny","message":<WHY>}`, the shape https://code.claude.com/docs/en/errors documents under "Permission prompt tool returned an invalid result".
The result has no structured content: the M7 hand run with Claude Code 2.1.353 showed that it refuses a permission answer that also carries structured content, with "Permission prompt tool returned an invalid result. Expected a single text block param with type="text" and a string text value.", and the fake Claude Code of the tests refuses it alike.
The adapter passes no `--permission-prompts`, whose default `host` sends the prompts to the `--permission-prompt-tool` tool (`claude --help` 2.1.353).

The tool sends the request to `POST /v1/agent-blocks/{block_id}/permission-requests` with the idempotency key `permission-<BLOCK_ID>-<TOOL_USE_ID>`.
The daemon decides it with `ApprovalPolicy::decide` for `ActionKind::ClaudeCodeTool` with the tool's name alone:

- a tool on the workspace's `claude_code_allowed_tools` is answered allow at once, with no approval and no `approval.requested` event;
- any other tool creates an approval of the action `claude_code_tool`, with the tool, its input cut to `MAX_AGENT_TOOL_INPUT_BYTES` and the block, which the tool waits for as `propose_semantic_correction` waits for its own, and answers allow only when a person approves it, and deny when a person denies it or its timeout does.

Every other end is deny, never allow and never a tool error: a refusal of the daemon, a daemon that cannot be reached, an outcome the server does not know, or a wait that ends.
The request, the approval and the outcome with its decider are items of the block's transcript and events of its workspace.
Only `noetaxisd workspace approvals set --allow-tool` on the daemon's machine changes the allow list; no protocol operation and no MCP tool writes it.

### One process per turn

A turn is one Claude Code process.
The daemon starts it, writes the turn's user message as one stream-json line, closes standard input, discards standard error, and reads standard output line by line; Claude Code ends once it wrote the turn's result; if the daemon is gone, it ends at its next write to standard output, which then fails.
Once the result is recorded, or the output closed, the process has `EXIT_GRACE` (10 s) to end, after which the daemon kills its process group and reaps it.
The first turn starts a new Claude Code session; every later turn, a message or a resume, starts a new process with `--resume` and the session ID recorded from the output, so Claude Code continues the same conversation.
A turn of a block whose earlier turns recorded no session ID starts a new session.
A message to a block whose turn runs is refused with `agent_block_busy`.
Each process runs as the leader of a new process group, so the processes it starts, its MCP server among them, are stopped with it.

### The child's environment

The environment is cleared, then given each variable of `agent::process::ALLOWED_VARS` that the daemon has, with the daemon's value:

| Variable | Why |
| --- | --- |
| `HOME` | Claude Code finds its own configuration and login under the home directory. |
| `PATH` | Claude Code and the tools it runs, such as a shell command, are found on it. |
| `USER`, `LOGNAME` | The user's names, which programs Claude Code runs may expect. |
| `SHELL` | The shell Claude Code's shell tool runs. |
| `TMPDIR` | The temporary directory. |
| `LANG`, `LC_ALL`, `LC_CTYPE`, `LC_MESSAGES`, `TZ` | Locale and time zone, so text and times read as the user's. |
| `CLAUDE_CONFIG_DIR` | The location of Claude Code's configuration when the user chose one (https://code.claude.com/docs/en/env-vars: "Override the configuration directory (default: `~/.claude`)"). |

A variable of the list that a registered source names as its password's variable is left out.
No other variable reaches the process: not the local token, a device credential or a source password, and no variable that authenticates Claude Code, which uses the login it keeps.
The working directory is `<state-dir>/agents/<BLOCK_ID>`, created 0700 at the block's first turn and kept, so every turn of a block runs in the same directory and none in the user's projects.

### What the adapter never does

- It never passes a flag or a permission mode that skips Claude Code's permission checks or accepts a tool call without asking: its one `--permission-mode` is `manual`, and it never passes `bypassPermissions`, `acceptEdits`, `auto`, `dontAsk` or `plan`.
- It never reads, writes or forwards Claude Code's configuration, authentication or internal storage: no code of the daemon builds a path under the home directory's `.claude`, its `.claude.json` or `CLAUDE_CONFIG_DIR`.
- The MCP configuration it writes is the owner-only file `<state-dir>/agent-runs/<BLOCK_ID>-<VERSION>.mcp.json`, outside every working directory, removed when the turn ends and swept when the daemon starts; it holds no secret, since `noetaxis mcp` reads the local token from the state directory itself.
- It never gives the process a credential of the daemon.
- It never touches the user's Codex or shell configuration.
- It never starts Claude Code by itself: only a client's create, message or resume starts a turn.
- It never lets a request choose the executable, an argument or the environment.

### States and restart

An Agent block is `running` while a turn runs, `idle` after a turn that ended with Claude Code's result (`turn_completed`), `failed` after a turn whose process ended without a result (`process_failed`), and `interrupted` after a stop of the daemon (`daemon_shutdown` or `daemon_restart`).
`idle` takes a message; `failed` and `interrupted` take a message or a resume, a resume needing a recorded session ID.

No Claude Code process outlives the daemon that runs it, and nothing starts one again but a client.
On SIGTERM or SIGINT, the driver of each running turn kills the process group, reaps it and records the block `interrupted` with `daemon_shutdown` and one `agent.interrupted` event, within the shutdown's work deadline, since it holds an admission the shutdown waits for; a turn whose result was recorded stays `idle`.
When `noetaxisd run` starts, before it listens, `agents::recover` records each block still `running`, which only a killed daemon leaves, `interrupted` with `daemon_restart` and one `agent.interrupted` event, starts no process, signals none (no process ID is recorded), and removes every MCP configuration file a killed daemon left.
A killed daemon's Claude Code keeps running its turn and its tools until its next write to standard output, which fails as the output's reader is gone, and ends then.
An interrupted block keeps its whole transcript, its session ID and its last result.

### Bounds

The bounds are the constants of `crates/noetaxis-protocol/src/agent.rs`, which [docs/protocol/v1.md](../protocol/v1.md), "Bounds", documents:

| Constant | Value | Bounds |
| --- | --- | --- |
| `MAX_AGENT_MESSAGE_BYTES` | 65536 | A user message, refused above it, and the text kept of an assistant message and of a turn's result. |
| `MAX_AGENT_TOOL_INPUT_BYTES` | 16384 | The JSON text kept of a tool's input, in a tool call, a permission request and its approval. |
| `MAX_AGENT_TOOL_RESULT_BYTES` | 32768 | The text kept of a tool's result. |
| `MAX_AGENT_EXCERPT_BYTES` | 1024 | The text kept of a progress note and of an unreadable line. |
| `MAX_AGENT_LINE_BYTES` | 4194304 | One output line; a longer one is dropped as it is read and recorded as an `invalid_line` with the reason `too_long`. |
| `DEFAULT_TRANSCRIPT_PAGE_ITEMS` | 100 | The items of a transcript page without a `limit`. |
| `MAX_TRANSCRIPT_PAGE_ITEMS` | 500 | The items of one transcript page. |

A cut text keeps a `truncated` flag of true.
Inside the daemon, a tool's name, a tool call's ID and a session ID are 1 to `MAX_AGENT_NAME_BYTES` (1024) bytes, else the line is `unexpected_shape`, and an entry's JSON text is at most `MAX_AGENT_ENTRY_BYTES` (1 MiB).
No line, however malformed, stops the daemon or another block.

### Device authorization

Every principal the listener authenticated, the local owner and every enrolled device that is not revoked, may create an Agent block, send it a message and resume it, and the message records that principal as its `sender`; any of them may decide the block's approvals (ADR 0039).
A device needs no terminal input grant for this.
What reaches the daemon's machine is a tool call, and every tool call Claude Code asks about needs the allow list, which only the administrator sets, or a person's approval, recorded with its decider; a revoked device is refused before any route runs.

Residual risk: a device that sends a message and approves the permission requests it causes runs, through Claude Code's tools, programs as the daemon's user on the daemon's machine, as a device holding the terminal input grant does, without holding it.
A tool on the allow list, and any tool Claude Code runs without asking (see "Limitations"), runs on any device's message with no person deciding.
So enroll only devices trusted as much as the daemon's user, keep the allow list to tools that change nothing, and read a tool's input before approving it; the [threat model](../security/threat-model.md), "Device messages as execution reach", states the same.

### The approval timeout and Claude Code's MCP timeouts

A permission request waits for its approval within the workspace's `timeout_ms`, 300000 ms (5 minutes) by default and at most one day, and the permission tool waits that long and 5 seconds more.
Claude Code has timeouts of its own on that call (https://code.claude.com/docs/en/env-vars): `MCP_TOOL_TIMEOUT`, 100000000 ms (about 28 hours) by default, longer than the longest approval timeout, and `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`, which for a stdio server defaults to 1800000 ms (30 minutes) and aborts a call whose server sent no response and no progress notification for that long.
The permission tool sends no progress notification, and the adapter forwards neither variable, so Claude Code takes their defaults or what the user's own Claude Code settings set.
An approval timeout up to 30 minutes is within both, and the default is.
With a longer one, Claude Code may stop waiting after 30 minutes; the approval then stays pending in the daemon until a decision or its timeout, and a decision after that point reaches no waiting call.
What Claude Code does with the tool call after such an abort is not documented and was not observed here; the daemon never answers allow for it.
Claude Code also waits up to `MCP_TIMEOUT`, 30 s by default, for the MCP server to connect before the first turn (https://code.claude.com/docs/en/cli-reference, `--permission-prompt-tool`).

### Provenance

An agent query made by the MCP server of an Agent block carries the block's ID as `agent_block_id`; the daemon checks that it is an Agent block of the request's session, refusing it with `unknown_agent_block` otherwise, and records it as the `origin_block_id` of the query and of its artifact's provenance, read by the artifact's show operation and carried by its `artifact.created` event.
A query made outside any Agent block names none, and its `origin_block_id` stays null.
This amends ADR 0035, where `origin_block_id` was always null: it now names the Agent block whose query produced the artifact, without a new field.

### The protocol change

The change is additive to version 1, as [ADR 0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) decided for the agent query, and `PROTOCOL_VERSION` stays 1:

- six new paths, the `AGENT_*_PATH` constants of `noetaxis_protocol::local` but `AGENT_QUERIES_PATH`, with the block type `agent` and its lifecycle states in the snapshot;
- five new event types, `agent.turn_started`, `agent.item_appended`, `agent.session_recorded`, `agent.turn_ended` and `agent.interrupted`, which a reader of an earlier version skips;
- five new error codes, `unknown_agent_block` (404), `agent_block_busy`, `agent_block_not_resumable` and `agent_block_not_running` (409) and `agent_spawn_failed` (422), which it keeps as unknown codes;
- the approval action `claude_code_tool`, read as an unknown action by a reader that does not know it;
- the optional `agent_block_id` of an agent query, and `origin_block_id` filled where an earlier daemon sent null;
- transcript entries tagged by `kind`, an unknown kind parsing as `AgentTranscriptEntry::Unknown`, and states, reasons and outcomes a reader does not know kept as `Unknown`.

[docs/protocol/v1.md](../protocol/v1.md), "Agent blocks", documents each operation with marked examples, [docs/mcp/tools.md](../mcp/tools.md) the permission tool, and the protocol crate still depends only on `serde`, `serde_json` and `thiserror`.

### The client

`noetaxis daemon agent create|send|resume|show|transcript` works as a local client and with `--device`.
`create`, `send` and `resume` print `ok <ID> seq=<N> state=running`, a block prints as `agent <ID> state=<STATE> reason=<REASON|-> claude_code_session=<ID|-> transcript_len=<N> session=<SESSION_ID> last_turn=<OUTCOME|->` with the last result's fields last, and a transcript item as `item <INDEX> <KIND>` with the fields of its kind; `transcript --follow` waits on the event stream until the block leaves `running`.
The module documentation of `crates/noetaxis-cli/src/daemon_agent.rs` is the specification of its lines.

### The fake and the fixture

CI cannot run Claude Code, which needs a login.
The tests replay Claude Code through `crates/noetaxis-daemon/examples/fake_claude.rs`, an example of `noetaxis-daemon` that `cargo test` builds and nothing installs: it records its arguments, environment and standard input, replays the lines its scenario names, and, for a permission or query step, launches the MCP server of its `--mcp-config` file and calls the tool `--permission-prompt-tool` names, as Claude Code does.
`crates/noetaxis-daemon/tests/fixtures/claude-code/transcript.jsonl` is one turn captured from Claude Code 2.1.353 through the adapter and scrubbed; its README records the command line, the date and the scrub, and the replay test reads every expected value from it.
The scenario lines the other tests write by hand are checked to use only fields the capture has.

### Verifying a new Claude Code version

When the installed Claude Code changes:

1. Run `claude --version` and `claude --help`, and compare the help text of every flag of the table above; read the documentation URLs of the table again.
2. Run `claude -p --input-format stream-json --output-format stream-json` without `--verbose` and check that it is still refused, or remove `--verbose` from the table and the code together.
3. Capture a turn again as the fixture README describes, keeping the state directory and the raw output in a scratch directory that is never committed, scrub it with the categories of its scrub record, and replace `transcript.jsonl` and the README's version, date and record.
4. Run `cargo build -p noetaxis-daemon --example fake_claude`, which builds the fake that selecting test targets does not, then `cargo test -p noetaxis-daemon --test agent_fixture --test agent_replay --test agents --test agents_recovery` and, after `cargo test --workspace --no-run`, which builds the sibling `noetaxisd` and the fake example, `cargo test --workspace --test daemon_agent --test daemon_agent_permissions --test daemon_mcp_docs`.
5. Change the verified version and the dates of this record.

A flag that changed meaning or disappeared changes `agent/args.rs`, its unit tests, this table and the argument assertions of `tests/agents.rs` together.

### CI

The new tests are ordinary tests of the workspace: the daemon's `tests/agents.rs`, `tests/agents_recovery.rs`, `tests/agent_replay.rs` and `tests/agent_fixture.rs`, and the CLI's `tests/daemon_agent.rs`, `tests/daemon_agent_permissions.rs` and `tests/daemon_agent_marker.rs`.
They run in the `Test` step of the `rust` job of `.github/workflows/ci.yml`, `cargo test --workspace`, which also builds the fake example, with no new step and no new job; the marker test runs against the job's PostgreSQL service and fails instead of skipping without it.
The `rust` and `rust-duckdb-only` jobs keep their names and their 30-minute timeouts, and the milestone adds no dependency, so nothing compiles twice.
The last recorded `rust` job took 17 min 22 s (ADR 0028, run 50234795558, before the MCP, agent query, approval and terminal block milestones).
The first CI runs that contain them, on pull request #36, 2026-12-19:

| Run | Commit | `rust` job | `Lint` | `Test` | `rust-duckdb-only` job |
| --- | --- | --- | --- | --- | --- |
| 50431577897 | cc07743 | 24 min 25 s, failed | 16 min 16 s | 7 min 33 s, failed | 11 min 37 s |
| 50439290303 | 81675c9 | 19 min 18 s | 10 min 49 s | 5 min 49 s | 8 min 55 s |

The first run failed two terminal tests, which 81675c9 fixed (ADR 0028 and "Evidence" above); its `Test` step stopped at the first failing test binary, so its time is not the whole step.
The `Lint` step, which compiles the same crates in both runs, took 16 min 16 s and then 10 min 49 s, so the runner's speed alone moves the job by about 5 minutes; the slower figure still leaves the job under its 30-minute timeout.

## Trade-offs

A process per turn pays Claude Code's start, its MCP server's start and the reload of the session on every turn, in exchange for a turn whose end is the process's end and a daemon that never keeps a process waiting between turns.
The permission tool decides by the tool's name only, so the allow list cannot allow a tool for some inputs and not others; a person sees the input in the approval.
Every enrolled device may drive an Agent block and approve its tools, which makes continuity across devices simple and widens what a device reaches.
Recorded texts are cut to their caps, so a long tool result is kept partly, flagged, and read whole only in Claude Code's own session.
The daemon depends on the stream-json shapes of one Claude Code version, verified by one capture; a field renamed by a later version makes its lines `unexpected_shape`, flagged, not wrong.

## Limitations

- Claude Code asks the permission tool only about a tool call Manual mode asks about.
  Manual mode runs file reads within the working directories and a built-in set of read-only shell commands without asking (https://code.claude.com/docs/en/permissions, "Permission system" and "Read-only commands").
  The user's own Claude Code settings, which the adapter neither reads nor overrides but for the permission mode, still apply: a tool call their `permissions.allow` rules, a `PreToolUse` hook or a mod the user installed approve (https://code.claude.com/docs/en/permissions, "Precedence among rules, hooks, and mods"), a read in a directory their `additionalDirectories` adds, and what managed settings decide, all run on an Agent block's turn with no approval and no `approval.requested` record.
  The capture, made before the adapter pinned the mode, shows the hole the pinned mode closes: its `init` line reported the permission mode `auto` from the user's settings, and Claude Code accepted the Bash call by itself (`"decision":"accept","source":"config","reason_type":"classifier"`), so no permission request reached the daemon.
- No test runs the real Claude Code: CI replays the capture through the fake, whose MCP client mode plays what the documentation says Claude Code does with the permission tool; a real permission request was not captured, and the hand-run end to end with real Claude Code belongs to the last milestone of Phase 5.
- A device that can message a block and approve its permission requests has execution on the daemon's machine ("Device authorization").
- An approval timeout above 30 minutes may outlast Claude Code's wait ("The approval timeout and Claude Code's MCP timeouts").
- A killed daemon's Claude Code is not stopped: the end of its input does not end a turn already running, so it keeps running the turn and its tools until its next write to standard output fails, and a tool it started may outlive it; the restarted daemon signals nothing, since it records no process ID.
- The transcript, the approvals and the working directory are not encrypted at rest; the state directory's modes protect them.
- Windows is not supported: the adapter uses Unix process groups and signals.

## Reversibility

The tables are migration step 10; a later step can add columns, and the wire types gain fields a reader of version 1 ignores.
Requiring a grant for messages from devices is a decision of `ApprovalPolicy::decide` and a refusal with the existing `policy_denied`, with no protocol change.
Passing a setting source list without `user`, so that the user's allow rules and hooks no longer let Claude Code run tools without asking, is a change of `agent/args.rs` and of the table above, after reading that version's help and capturing a turn with it.
Setting a per-server timeout in the run-local MCP configuration, which https://code.claude.com/docs/en/env-vars says overrides `MCP_TOOL_TIMEOUT` for that server and raises its idle window, would let a longer approval timeout hold; it is a change of `agent/mcp_config.rs`.
A long-lived process per block would replace the driver of a turn, not the protocol.
Another agent's adapter would be a module beside `agent`, with its own record.

## Evidence

Each test below exists under `crates/`, checked with `grep -rn 'fn <name>' crates`, and none is ignored.
[docs/cross-device-tests.md](../cross-device-tests.md), "Agent blocks", maps the cases to them.

- The replay of the capture: `crates/noetaxis-daemon/tests/agent_replay.rs`, `a_replayed_capture_reaches_the_event_stream_and_the_block_state` and `the_scenario_lines_of_the_agent_tests_have_the_shape_of_the_capture`.
- The fixture's scan: `crates/noetaxis-daemon/tests/agent_fixture.rs`, `every_fixture_file_is_free_of_personal_data` and `the_scan_detects_a_seeded_sample_of_each_category`.
- The argument list, on what the fake received for a first and a resumed run: `crates/noetaxis-daemon/tests/agents.rs`, `the_fake_receives_the_documented_arguments_for_a_first_and_a_resumed_run`; unit tests `agent::args::tests::a_first_turn_passes_the_documented_flags_in_order`, `agent::args::tests::a_resumed_turn_adds_the_resume_flag_and_the_session_id_last` and `agent::args::tests::every_turn_pins_the_manual_permission_mode_once` in `crates/noetaxis-daemon/src/agent/args.rs`.
- The configuration isolation, with the home directory's `.claude`, `.claude.json` and `CLAUDE_CONFIG_DIR` as sentinel files of mode 000 that a daemon running as their owner cannot read, unchanged and with nothing added after a run, a failed turn and a resume: `crates/noetaxis-daemon/tests/agents.rs`, `the_daemon_reads_and_writes_nothing_of_claude_codes_own_configuration`.
- The environment: unit tests `agent::process::tests::the_environment_holds_the_allowed_variables_the_daemon_has_and_nothing_else` and `agent::process::tests::a_bare_name_is_looked_up_on_the_path_and_a_path_is_made_absolute` in `crates/noetaxis-daemon/src/agent/process.rs`; `agent::mcp_config::tests::the_document_names_one_stdio_server_bound_to_the_block` in `crates/noetaxis-daemon/src/agent/mcp_config.rs`.
- The bounds and unreadable lines: `crates/noetaxis-daemon/tests/agents.rs`, `oversize_texts_and_unreadable_lines_are_bounded_and_flagged_without_a_crash`; unit tests `agent::stream::tests::lines_longer_than_the_cap_are_dropped_as_they_are_read`, `agent::stream::tests::unreadable_lines_are_flagged_and_texts_are_cut_to_their_caps`, `agent::stream::tests::the_known_lines_map_to_their_entries_and_unknown_fields_are_ignored`, `agent::stream::tests::a_result_line_ends_the_turn_with_its_outcome_and_text` and `agent::stream::tests::the_user_message_is_one_stream_json_line` in `crates/noetaxis-daemon/src/agent/stream.rs`; `agent::tests::bounded_text_cuts_at_a_character_boundary_and_flags_the_cut` and `agent::tests::messages_are_bounded_and_not_blank_and_the_caps_hold_their_order` in `crates/noetaxis-protocol/src/agent.rs`; `store::agents::tests::the_largest_entry_under_the_caps_fits_the_entry_bound` in `crates/noetaxis-daemon/src/store/agents.rs`.
- Tool permissions through the block's MCP server: `crates/noetaxis-cli/tests/daemon_agent_permissions.rs`, `a_permission_request_through_the_blocks_mcp_server_is_approved_by_a_second_client`, `a_permission_request_nobody_answers_is_denied_by_the_approval_timeout` and `an_allowed_tool_is_not_prompted_while_a_tool_off_the_list_needs_an_approval`; through the route, `crates/noetaxis-daemon/tests/agents.rs`, `permission_requests_are_decided_by_the_allow_list_replayed_by_key_and_refused_without_a_turn`; unit tests `mcp::tools::tests::a_permission_answer_has_the_shape_of_a_permission_prompt_tool`, `mcp::tools::tests::only_the_approval_of_the_tool_in_the_block_answers_a_permission` and `mcp::tools::tests::only_a_server_bound_to_an_agent_block_declares_the_permission_tool_last` in `crates/noetaxis-cli/src/mcp/tools.rs`, and `service::approvals::tests::a_tool_permission_is_an_approval_of_its_agent_block_and_reads_as_its_action` in `crates/noetaxis-daemon/src/service/approvals.rs`.
- A device resuming the session: `crates/noetaxis-daemon/tests/agents.rs`, `a_message_from_an_enrolled_device_resumes_the_session_as_that_device`, and `a_late_client_finds_the_block_and_a_running_turn_takes_no_message`.
- Restart and shutdown: `crates/noetaxis-daemon/tests/agents_recovery.rs`, `kill_9_and_a_restart_leave_a_running_agent_block_interrupted_once_with_its_transcript` and `a_graceful_stop_interrupts_a_running_agent_block_and_leaves_no_claude_code_process`.
- Refusals that start nothing: `crates/noetaxis-daemon/tests/agents.rs`, `a_claude_code_that_cannot_start_refuses_the_block_and_records_nothing` and `unknown_blocks_and_malformed_requests_are_refused_and_start_nothing`; unit test `service::agents::tests::messages_are_checked_and_ids_that_name_no_block_are_unknown_agent_blocks` in `crates/noetaxis-daemon/src/service/agents.rs`.
- Provenance: `crates/noetaxis-cli/tests/daemon_agent_permissions.rs`, `an_artifact_of_a_query_through_the_blocks_mcp_server_names_the_block_and_others_none`; `crates/noetaxis-daemon/tests/store.rs`, `an_agent_query_names_the_agent_block_it_came_from_in_its_query_and_artifact`; unit test `message::tests::an_artifact_of_an_agent_block_query_names_the_block_in_its_provenance` in `crates/noetaxis-protocol/src/message.rs`.
- The secret marker: `crates/noetaxis-cli/tests/daemon_agent_marker.rs`, `the_marker_reaches_no_agent_block_surface_at_the_default_log_level` and `the_marker_reaches_no_agent_block_surface_at_the_most_verbose_log_level`.
- The client: `crates/noetaxis-cli/tests/daemon_agent.rs`, `the_help_lists_the_agent_commands_and_their_lines`, `agent_blocks_are_created_messaged_resumed_shown_and_followed_as_a_local_client` and `agent_blocks_are_created_messaged_resumed_shown_and_followed_as_an_enrolled_device`; unit tests `daemon_agent::tests::an_agent_block_prints_its_state_session_and_last_result_last`, `daemon_agent::tests::every_transcript_item_prints_as_one_line_with_its_text_last`, `daemon_agent::tests::an_item_of_an_unknown_kind_is_skipped_with_a_note` and `daemon_agent::tests::agent_events_add_their_states_item_session_or_result_and_other_events_nothing` in `crates/noetaxis-cli/src/daemon_agent.rs`.
- The store: `crates/noetaxis-daemon/tests/store.rs`, `an_agent_block_is_created_once_per_key_in_an_open_session_with_its_block_and_first_message`, `every_agent_turn_records_one_event_per_change_and_ends_exactly_once`, `a_running_agent_block_is_interrupted_exactly_once_and_keeps_its_transcript`, `an_agent_transcript_is_read_by_bounded_pages_after_an_index` and `a_tool_permission_is_recorded_with_its_approval_or_with_the_policy_outcome`; `crates/noetaxis-daemon/tests/store_migrations.rs`, `the_store_is_at_version_10_with_keys_sources_queries_device_secret_hashes_attributions_query_policies_approvals_terminals_and_agent_blocks_by_step`, `a_version_9_store_with_data_is_migrated_to_version_10_with_its_data_intact` and `the_agent_tables_keep_each_block_and_its_transcript_in_order`; unit tests `store::agents::tests::stored_names_parse_back_and_match_the_protocol` and `store::agents::tests::every_entry_kind_is_named_as_on_the_wire` in `crates/noetaxis-daemon/src/store/agents.rs`.
- The additive protocol change: unit tests `error::tests::agent_block_codes_have_their_wire_names_and_differ_from_internal` in `crates/noetaxis-protocol/src/error.rs`, `event::tests::agent_events_carry_transcript_items_and_their_states_parse` in `crates/noetaxis-protocol/src/event.rs`, `message::tests::a_claude_code_tool_approval_names_its_agent_block_and_bounds_its_input` in `crates/noetaxis-protocol/src/message.rs`, and, in `crates/noetaxis-protocol/src/agent.rs`, `agent::tests::every_agent_record_and_body_round_trips_and_ignores_unknown_fields`, `agent::tests::a_transcript_entry_of_an_unknown_kind_is_kept_as_unknown_in_its_item`, `agent::tests::states_reasons_and_outcomes_have_their_wire_names_and_keep_unknown_text` and `agent::tests::a_resume_without_a_message_has_an_empty_body_and_the_tagged_entries_keep_their_kind`; `crates/noetaxis-protocol/tests/doc_completeness.rs`, `version_1_document_names_every_error_code_event_type_close_code_stream_message_and_path` and `version_1_document_names_every_agent_block_state_reason_outcome_entry_kind_and_cap`, and `crates/noetaxis-protocol/tests/doc_examples.rs`, `every_protocol_document_example_parses_as_its_marked_type`.
- The MCP documents: `crates/noetaxis-cli/tests/daemon_mcp_docs.rs`, `docs_mcp_documents_every_declared_tool_with_its_exact_schema_and_a_valid_example` and `every_example_call_answers_a_result_with_the_documented_fields`, which run the `permission_prompt` examples against a server bound to a real Agent block.

Upstream facts: the help text quoted above is that of `claude --help` of Claude Code 2.1.353 on 2026-12-19; the documentation pages are https://code.claude.com/docs/en/cli-reference, https://code.claude.com/docs/en/headless, https://code.claude.com/docs/en/errors, https://code.claude.com/docs/en/env-vars, https://code.claude.com/docs/en/permission-modes, https://code.claude.com/docs/en/permissions, https://code.claude.com/docs/en/sessions and https://code.claude.com/docs/en/settings, read the same day.
