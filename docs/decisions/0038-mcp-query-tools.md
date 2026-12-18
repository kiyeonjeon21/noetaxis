# ADR 0038: MCP query tools

Status: Accepted (2026-12-18)

## Context

[ADR 0033](0033-mcp-read-tools-and-output-bounds.md) gave `noetaxis mcp` nine read tools, each answering something the daemon already holds, and left running a query and reading its result to a later milestone.
This milestone adds them: an agent runs a read-only query whose result becomes workspace state, visible to every attached client, and reads that result back.

What the daemon already offers for it:

- the agent query operation, `POST /v1/sessions/{session_id}/agent-queries`, which creates an SQL block and queues its query in one keyed write, attributed to the principal the daemon authenticated, under the workspace's query policy ([ADR 0034](0034-agent-request-identification-and-attribution.md), [ADR 0037](0037-query-policy-engine.md));
- the reads of a query and of an artifact's metadata, and the page of an artifact's rows as an Arrow IPC stream, at most 8192 rows by default ([ADR 0023](0023-artifact-storage-and-portable-export.md));
- the idempotency rule of every mutating request: a replayed key answers the first response, and the same key with another request is `idempotency_key_reused` ([ADR 0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md)).

What the server has to settle:

- the operation answers a queued query, and an agent wants its result;
- an agent pays for every byte of a result in its context, and a query can return millions of rows;
- MCP has no retry key of its own: rmcp 3.16.0's `CallToolRequestParams` carries `_meta`, the tool's name, its arguments, and the input responses and request state of a call the server asked to complete, nothing that identifies one call across a reconnection (`src/model.rs`, lines 4528 to 4560), so a retried call is a new call to the server;
- the agent's text, its statement and the rows it reads, is untrusted.

## Alternatives

### The tools

- **One tool that runs a query and answers every row.**
  Rejected: the result is unbounded, which is what ADR 0033's caps exist to prevent.
- **One tool that queues a query and another that polls its state.**
  Rejected: an agent would spend calls polling, and nothing in the agent's work is done between the two; the server can wait for it within a bound.
- **Two tools: `execute_query`, which runs a query, waits for its end and answers a bounded preview, and `inspect_artifact`, which reads a bounded page of any artifact of the workspace.**
  The preview answers the common small result in one call, and the page reads on when the agent needs more.
  This is the chosen option.

### The idempotency key

- **A key the server generates for each call.**
  Rejected: a call retried after a lost answer, a timeout of the agent's client or a restart of the server would get a new key and run the query again, a second block, query and artifact the agent never asked for.
- **A key derived from the arguments, such as a hash of the statement and the source.**
  Rejected: an agent that means to run the same statement twice, such as after the data changed, could not, and the replay of an old result would look like a fresh one.
- **A key the agent supplies as an argument, sent as the protocol's idempotency key.**
  The agent knows whether a call is a retry or a new query, so it says so: the same key for a retry, a new key for a new query.
  This is the chosen option.

### Waiting

- **No wait: answer the queued query.**
  Rejected for the reason of the two-tool alternative above.
- **Wait as long as the query runs.**
  Rejected: a policy timeout can be a day, and an MCP call that does not answer looks to the agent like a hung server.
- **Wait within a bound, then answer an error that names the query, which a call with the same key reaches again.**
  This is the chosen option.

## Choice

### `execute_query`

Arguments: `source_id`, `statement` (at least 1 character) and `idempotency_key` (1 to 128 printable ASCII characters without a space, the protocol's rule for a key, so the server refuses any other with `invalid_arguments` before it asks the daemon).
The server checks that the source is one of the bound workspace's, as every tool that names a source does, then sends the agent query with the statement, the source, the agent's key and the client label the agent reported in its MCP handshake (`clientInfo`), which the daemon records as reported by the client; a label the protocol would refuse is left out.
It reads the query until it leaves `queued` and `running`, with pauses from 10 to 250 milliseconds, for at most 60 seconds, longer than the default statement timeout of 30 seconds; then it reads the artifact's metadata and its first page.
The tool is declared not read-only, non-destructive and idempotent in its annotations: it records workspace state, destroys nothing, and a repeated call with the same arguments, the key among them, records nothing more.

A successful result holds `query_id`, `sql_block_id`, `artifact_id`, `table_block_id`, `columns` (each `name` and Arrow `type`), `row_count`, `artifact_truncated`, `rows` and `truncated`.
A query that ends `failed` is the tool error of its own error code, such as `read_only`, `statement_timeout`, `query_failed`, `source_unavailable` or `quota_exceeded`, with a message that names the query.
One that ends `cancelled` or `interrupted` is the server's code `query_not_completed`, and one still queued or running at the end of the wait is `query_still_running`, naming the query, which keeps running.
A refusal of the daemon keeps its code, such as `policy_denied`, `idempotency_key_reused` or `session_closed`.

### `inspect_artifact`

Arguments: `artifact_id`, `offset` (from 0, 0 when absent) and `limit` (1 to 200, 50 when absent).
The server reads the artifact's metadata and refuses one of another workspace with `unknown_artifact` and the same message as an artifact no one has, then reads the page from the daemon.
A successful result holds `artifact_id`, `columns`, `row_count`, `offset`, `rows`, `next_offset` (null when the page reaches the last row) and `truncated`.
The tool is declared read-only.

### The preview and the page caps

Rows are the items of both results, each one JSON array with one value per column, decoded from the Arrow IPC page ([`src/mcp/rows.rs`](../../crates/noetaxis-cli/src/mcp/rows.rs)): a number, a string, a boolean, null, or an array for a list; a real that is not a number, a decimal, a date, a time, a timestamp, an interval and a blob are strings, so no value loses a digit.
The bounds of ADR 0033 apply unchanged, so a row is kept or dropped whole and never cut inside a string or a UTF-8 sequence, and the items cap is also the rows cap:

| Result | Rows asked of the daemon | Cut by | `truncated` |
| --- | --- | --- | --- |
| `execute_query` | the first 50, at most `--max-items` | `--max-items`, `--max-bytes` | the preview holds fewer rows than `row_count` |
| `inspect_artifact` | `limit`, 50 by default, at most `--max-items` | `--max-items`, `--max-bytes` | the page holds fewer rows than `limit` asked for and the artifact has from `offset` |

`artifact_truncated` is apart from `truncated`: it says the query policy, or the daemon's own artifact caps, cut the artifact itself, which `inspect_artifact` cannot read past.
`next_offset` is computed with the rows the bounds kept, so an agent reads on from it whether a cap or `limit` ended the page.

### The query policy

The server applies no policy of its own: the daemon decides every agent query by the workspace's policy ([ADR 0037](0037-query-policy-engine.md)), so a client that sends the operation directly gets the same decision, and no tool reads the statement to decide anything.
No tool writes the policy.

### Retrying

A call with the same key and arguments reaches the same query: before it completed, the daemon answers the first response and the server waits again; after, the server reads the completed query and its artifact again.
The daemon's fingerprint of the request holds the principal and the body, the client label among it, so the same key with another statement or source, from another principal, or from an agent that reports another label, is refused with `idempotency_key_reused` rather than answered another's result.
A request the daemon refused before writing, such as a policy denial, keeps no key, so the agent can send it again with the same key once the policy allows it.

This extends ADR 0033: two tools, their arguments, their error codes and the rule that the items of a query result are rows.

## Trade-offs

An agent has to choose keys, and an agent that reuses a key for a new query gets the old result back, with the same `query_id`, rather than a new run.
A call can hold the agent for up to 60 seconds, and a longer query costs it a second call.
Waiting reads the query again after pauses that grow from 10 to 250 milliseconds, one small request each, instead of following the event stream, which would need a WebSocket per call.
A preview of 50 rows is small for a wide analysis, which pages on with `inspect_artifact`; one items cap for rows and for discovery items keeps one pair of flags for every tool.

## Limitations

- The wait bound is fixed; a query whose policy allows more than 60 seconds needs a retry with the same key.
- A row larger than the bytes cap is never shown, as an item larger than the cap is never shown by any tool; the agent can select fewer columns.
- The client label is part of the request's fingerprint, so an agent that reports another version after an upgrade cannot replay a key it used before.
- A column of a type the server cannot write, such as a timestamp in seconds or a large binary, is `result_unreadable` rather than a guess.

## Reversibility

A tool, an argument, a result field or an error code can be added without breaking an agent.
The wait bound and the preview size are constants of `src/mcp/tools.rs`; making them flags is additive.
A key the server generates could be offered beside the agent's as an optional argument; removing the agent's key would break the retry rule this record documents.

## Evidence

- `crates/noetaxis-cli/tests/daemon_mcp_query.rs`, against a real `noetaxisd`:
  `execute_query_answers_a_bounded_preview_of_a_small_and_a_large_result` (the fields and the rows of a small result against `noetaxis daemon query show`, `artifact show` and `artifact page`, a result of 5000 rows previewed as 50 with `truncated` true, and `--max-items` and `--max-bytes` cutting whole rows within the cap);
  `inspect_artifact_reads_pages_that_match_the_daemons_pages_within_the_caps` (a first, a middle, a last and a past-the-end page equal to the daemon's pages, the caps with `next_offset`, invalid arguments, and an unknown artifact and one of another workspace refused alike);
  `writes_and_several_statements_are_tool_errors_that_change_and_keep_nothing` (`INSERT`, `UPDATE`, `DELETE`, `DROP`, `CREATE` and two statements, each `read_only` with the source file and its graph unchanged and no artifact or Table block, each followed by a read that succeeds);
  `each_policy_limit_and_the_defaults_cap_or_deny_as_the_policy_adr_states` (the defaults, rows and bytes capped, the timeout and a source outside the allowed set denied, a reset);
  `repeating_a_key_answers_the_same_query_and_records_nothing_more` (the same answer from the same and from a new server with the snapshot, its sequence number included, unchanged, and the key with another statement refused);
  `prompt_like_text_in_statements_and_rows_changes_no_outcome_or_code` (pairs of a capped read, a refused write and a denied source with and without instructions in comments, literals and rows);
  `the_events_and_the_artifact_of_an_agent_query_name_its_attribution` (the event lines of `noetaxis daemon follow` and the provenance of `artifact show`).
- `crates/noetaxis-cli/tests/daemon_mcp_remote.rs`, `an_enrolled_device_executes_and_inspects_queries_attributed_to_its_device_id`: a device's query attributed to its device ID as the local client and the device read it, and its key refused to the local owner.
- `crates/noetaxis-cli/tests/daemon_mcp.rs`, `the_server_completes_the_handshake_lists_nine_tools_and_answers_every_tool`, `every_tool_is_cut_at_the_items_cap_and_at_the_bytes_cap_and_says_so` and `daemon_errors_are_tool_errors_and_a_later_call_succeeds`: the two tools in the tool set, its caps and its errors.
- `crates/noetaxis-cli/src/mcp/tools.rs`, unit tests `a_query_is_waited_for_until_its_final_state_or_the_deadline` and `query_and_page_arguments_are_checked_before_anything_is_asked`; `crates/noetaxis-cli/src/mcp/rows.rs`, `every_row_is_one_array_with_a_json_value_per_column`; `crates/noetaxis-cli/src/mcp/bounds.rs`, `fields_that_depend_on_the_kept_items_are_bounded_with_them_at_every_size`.
- `crates/noetaxis-cli/tests/daemon_mcp_docs.rs`: docs/mcp documents both tools with their declared schemas, and their example calls run.
