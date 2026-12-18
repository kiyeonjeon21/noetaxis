# Claude Code transcript fixture

`transcript.jsonl` is the standard output of one real Claude Code turn, captured once from the installed Claude Code through the adapter of `noetaxisd` and then scrubbed.
It was not written by hand: every line is a line Claude Code wrote, and the scrub only replaced the values listed below.
`tests/agent_replay.rs` replays it through the fake Claude Code (`examples/fake_claude.rs`) against a real `noetaxisd`, and `tests/agent_fixture.rs` scans every file of this directory for personal data.

## Capture

- Claude Code version: `claude --version` printed `2.1.353 (Claude Code)`.
- Date: 2026-12-18, 21:30 UTC.
- Turn: one first turn of a new Agent block, which made one Bash tool call, got its result, answered, and ended with a `success` result.

The capture ran the built `noetaxisd` on a state directory in a scratch directory, with its Claude Code setting pointed at a wrapper script that ran the real `claude` with the same arguments and copied its standard output to a scratch file:

```sh
#!/bin/bash
set -o pipefail
<CLAUDE> "$@" | tee <SCRATCH>/stdout-1.jsonl
```

The commands, with the scratch directory written as `<SCRATCH>`:

```sh
noetaxisd run --state-dir <SCRATCH>/state --claude-code <SCRATCH>/bin/claude --log-level info
noetaxis daemon --state-dir <SCRATCH>/state workspace create capture --idempotency-key cap-ws
noetaxis daemon --state-dir <SCRATCH>/state session create <WORKSPACE_ID> --idempotency-key cap-se
noetaxisd --state-dir <SCRATCH>/state workspace approvals set --allow-tool Bash <WORKSPACE_ID>
noetaxis daemon --state-dir <SCRATCH>/state agent create <SESSION_ID> --idempotency-key cap-agent --message 'Run the shell command `echo noetaxis-capture` with the Bash tool, then answer in one short sentence with what it printed.'
noetaxis daemon --state-dir <SCRATCH>/state agent transcript --follow <BLOCK_ID>
```

The exact command line the adapter ran, as the wrapper received it, with the state directory written as `<SCRATCH>/state`:

```sh
claude -p --input-format stream-json --output-format stream-json --verbose --mcp-config <SCRATCH>/state/agent-runs/<BLOCK_ID>-1.mcp.json --strict-mcp-config --permission-prompt-tool mcp__noetaxis__permission_prompt
```

Its working directory was the block's `<SCRATCH>/state/agents/<BLOCK_ID>`, its environment held only `HOME`, `LANG`, `LOGNAME`, `PATH`, `SHELL`, `TMPDIR` and `USER` of the allowlist (and the `PWD`, `SHLVL` and `_` the wrapper's shell sets), and its standard input was the one stream-json line of the user message above.

The transcript the daemon recorded from it was, in order: the user message, `progress` `session started`, the `tool_call` of Bash with `{"command":"echo noetaxis-capture","description":"Print the capture marker text"}`, its `tool_result` `noetaxis-capture`, the `assistant_message` ``It printed `noetaxis-capture`.``, and the `turn_result` `success`.
The block ended `idle` with the reason `turn_completed`.

## What the capture shows

- The output has six lines: `system` of subtype `init`, `assistant` with a `tool_use` block, `rate_limit_event`, `user` with a `tool_result` block, `assistant` with a `text` block, and `result`.
- Every line carries the session ID, and the `init` line names the MCP server `noetaxis` of the run-local configuration as `connected`, with the source `dynamic`.
- Lines and fields the parser does not know, such as `rate_limit_event`, the `caller` of a `tool_use` block, `wire_tool_inputs` and `tool_result_meta`, are ignored; the parser needed no change.
- The `init` line reports the `permissionMode` `auto`, which came from the user's own Claude Code settings: at the time of the capture the adapter passed no permission mode.
  It now passes `--permission-mode manual` on every turn for this reason (ADR 0041, "The permission mode"); the command line above is the one of the capture, without it.
  The `tool_result_meta` of the Bash call reports `"decision":"accept","source":"config","reason_type":"classifier"`, so Claude Code accepted the call itself and did not call the permission prompt tool; the transcript holds no `permission_request`.

## Scrub record

Each value below was replaced in `transcript.jsonl`; nothing else was changed, and the line order and every field name were kept.

| Category | Where | Count | Placeholder |
| --- | --- | --- | --- |
| Working directory (home path and user name in it) | `init` `cwd` and `original_cwd` | 2 | `/scrubbed/work` |
| Home path and user name | `init` `memory_paths.auto` | 1 | `/scrubbed/home/.claude/projects/scrubbed/memory/` |
| Local socket path | `init` `messaging_socket_path` | 1 | `/scrubbed/socket` |
| Tools of the user's own setup | `init` `tools` | 29 removed | the list keeps only `Bash` and the 12 `mcp__noetaxis__` tools of the run-local server |
| Slash commands of the user's setup | `init` `slash_commands` | 104 removed | `[]` |
| Terminal slash commands of the user's setup | `init` `terminal_slash_commands` | 5 removed | `[]` |
| Agents of the user's setup | `init` `agents` | 18 removed | `[]` |
| Skills of the user's setup | `init` `skills` | 69 removed | `[]` |
| Plugins of the user's setup, with their home paths and, in one synced plugin's path, two account and organization UUIDs | `init` `plugins` | 15 removed | `[]` |
| Account rate limit, plan, credit state and usage scope identifier | `rate_limit_event` `rate_limit_info` | 1 | `{"status":"allowed"}` |
| Login credential expiry | `result` `credential_expires_at` | 1 | `1970-01-01T00:00:00.000Z` |
| Claude Code session ID | `session_id` of every line | 6 | `11111111-1111-4111-8111-111111111111` |
| Message and event UUIDs | `uuid` of every line | 6 | `00000000-0000-4000-8000-000000000001` to `00000000-0000-4000-8000-000000000006`, in order |
| API message IDs | `message.id` | 2 | `msg_scrubbed_1`, `msg_scrubbed_2` |
| API request IDs | `request_id` | 2 | `req_scrubbed_1`, `req_scrubbed_2` |
| Tool use IDs | `tool_use` `id`, `tool_result` `tool_use_id`, `wire_tool_inputs` key, `tool_result_meta` `id` | 4 | `toolu_scrubbed_1` |

No email address, API key, OAuth or bearer token, or JWT was in the capture.
A final sweep for any home path or the user name in free text, such as message texts and tool inputs, found none after the replacements above.
Token usage, cost, model name, timestamps, Claude Code's capability list and the permission mode were kept: they identify no account or person.

## Scan

`cargo test -p noetaxis-daemon --test agent_fixture` scans every file of this directory, this README included, for email addresses, token shapes (Anthropic API keys and OAuth tokens, other `sk-` keys, bearer tokens, JWTs), home directory paths and the running user's name, and account, organization and user identifiers (UUIDs, server-made `msg_`, `req_` and `toolu_` IDs, and identifier fields), and fails on any hit that is not one of the placeholders above.
Its test `the_scan_detects_a_seeded_sample_of_each_category` shows each category is detected.
