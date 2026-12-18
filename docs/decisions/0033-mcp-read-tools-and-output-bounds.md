# ADR 0033: MCP read tools and output bounds

Status: Accepted (2026-12-18)

## Context

`noetaxis mcp` ([ADR 0031](0031-mcp-server-placement-and-transport.md)) serves an external agent bound to one workspace and session ([ADR 0032](0032-mcp-agent-identity-and-attribution.md)).
This milestone gives it read-only discovery: list sources, describe the schema and a table, inspect relationships, read the semantic model, resolve a business term, read metric definitions, validate SQL without running it, and retrieve verified knowledge.
Running a query, reading results and proposing a semantic correction are later milestones.

Every answer is something the daemon already holds, through session protocol version 1 and its read operations ([ADR 0030](0030-protocol-read-operations-for-discovery.md)).
An agent pays for every byte of a tool result in its context, a source can have thousands of tables or columns, and a result an agent cannot tell was cut misleads it.
rmcp's documentation of `call_tool` says that MCP clients typically render a JSON-RPC error opaquely, so the caller sees the message of a failure only in a tool result with `isError: true` (`src/handler/server.rs` of rmcp 3.16.0, lines 631 to 658).

## Alternatives

- **Few general tools, such as one `read` tool with a kind argument.**
  Rejected: a tool per question gives each its own input schema, which an agent reads to know what to ask, and its own documented result.
- **Caps that differ per tool.**
  Rejected for this milestone: the results are all lists of records of similar size, so one items cap and one bytes cap, the same for every tool, are simpler to document, to lower and to test.
- **Cutting a result inside an item or a string to fill the byte cap.**
  Rejected: a cut string or a half item is data the agent cannot tell from a whole one, and a cut inside a UTF-8 sequence or a JSON token breaks the result.
- **`validate_sql` answering a write as a tool error.**
  A write is refused, but the statement was validated: the agent still needs the route, and a batch of statements can hold reads and writes.
  Rejected: a refused statement is an answer, `read_only: false` with the refusal code `read_only`, as the protocol's `ValidateStatementResponse` already answers it; a tool error is left for a validation that could not happen, such as an unavailable source.
- **`validate_sql` taking one statement.**
  Rejected: a list of statements lets an agent check the variants it considers in one call, and makes the items cap mean the same for this tool as for the others.

## Choice

### The tools

Each tool's input schema is a JSON Schema object that names its properties and allows no other (`additionalProperties: false`); arguments that do not fit it are the tool error `invalid_arguments`.
Each tool is declared read-only and non-destructive in its annotations.
Every tool that takes `source_id` first lists the bound workspace's sources and refuses a source that is not one of them with `unknown_source`, with the same message whether no source has the ID or a source of another workspace has it.

| Tool | Arguments | Protocol operations | Items | What each item is |
| --- | --- | --- | --- | --- |
| `list_sources` | none | list sources | `sources` | a source's `id`, `name`, `kind` and password-free `location` |
| `describe_schema` | `source_id` | list sources, source schema | `tables` | a table's `schema`, `name`, `row_count` and column names |
| `describe_table` | `source_id`, `table`, `schema`? | list sources, source schema | `columns` | a column's `name`, `declared_type`, `nullable`, `ordinal` and declared foreign keys |
| `list_relationships` | `source_id`, `table`? | list sources, show source | `relationships` | a relationship's `key`, `from`, `to`, `kind`, `status` and `confidence` |
| `get_semantic_model` | `source_id` | list sources, semantic model | `entities` | an entity with its dimensions, measures and associations |
| `resolve_term` | `source_id`, `term`, `limit`? | list sources, resolve terms | `matches` | a matching term, its kind, its target and its score |
| `list_metrics` | `source_id`, `entity`? | list sources, semantic model | `metrics` | a measure with its entity, table, aggregation, column and grain |
| `validate_sql` | `source_id`, `statements` | list sources, validate statement for each statement | `results` | a statement's `index`, `route`, `read_only` and `refusal` |
| `get_verified_knowledge` | `source_id` | list sources, verified knowledge | `items` | a declared or approved item with its status and, if approved, its decision |

`describe_table` matches the table name exactly, else without regard to ASCII case when that names one table; a name it does not find is `unknown_table`, and a name of several schemas without `schema` is `ambiguous_table`.
`resolve_term` sends `limit` to the daemon, which answers 5 matches by default and at most 50.
`list_metrics` with an `entity` that names no entity answers no metric.
`validate_sql` runs nothing: for each statement the daemon routes it and runs the connector's read-only check, so a write or several statements in one is `read_only: false` with `refusal.code` `read_only`, and the workspace and the source are unchanged.
`get_verified_knowledge` answers only items of status `declared` or `approved`; an approved item carries its decision, `accepted` or `rejected`, who recorded it and when; nothing `inferred`, `observed` or `generated` is in it.

### The result and its bounds

A successful result is one JSON object, the structured content of the tool result and, as the same compact JSON text, its one text content: the fields that say what it answers (`source_id` and `revision`, `workspace_id` and `session_id` for `list_sources`, the table for `describe_table`), the items, and the boolean `truncated`, always present.
Two caps bound it, the same for every tool:

| Cap | Default and highest | Lowest | Flag | Bounds |
| --- | --- | --- | --- | --- |
| items | 200 | 1 | `--max-items <N>` | the number of items |
| bytes | 65536 | 256 | `--max-bytes <BYTES>` | the length in bytes of the result's compact JSON text |

The server keeps the longest prefix of the items, in the daemon's order, that fits both caps, so it drops whole items from the end and never cuts inside an item, a string or a UTF-8 sequence.
`truncated` is true exactly when an item was dropped.
`validate_sql` validates only the statements within the items cap, and the result is `truncated` when there were more.
A result whose fields alone, with no item, exceed the bytes cap is the tool error `result_too_large`.
The flags can only lower the caps: a value above the default or below the lowest is a usage error with exit status 2.
No tool returns rows in this milestone, so there is no rows cap.

### The error shape

Every failure of a declared tool is a tool result with `isError: true` whose structured content, and the JSON text of its one text content, is `{"error":{"code":<CODE>,"message":<MESSAGE>}}`, with nothing else.
`code` is stable:

- the wire code of the daemon's refusal, such as `unknown_source`, `source_not_discovered`, `source_unavailable`, `secret_unavailable` or `invalid_request`, or the same protocol code for what the server refuses itself as the daemon would: `unknown_source` for a source of another workspace, `source_not_discovered` for `list_relationships` on a source without a discovery, and `internal` for a result the server cannot write;
- `daemon_unreachable`: the daemon could not be found, reached or understood;
- `invalid_arguments`: the arguments do not fit the tool's input schema;
- `unknown_table` and `ambiguous_table`: of `describe_table`;
- `result_too_large`: the result's fields alone exceed the bytes cap.

`message` is for a person and is never parsed: the daemon's message, which holds no credential by the protocol's rule, or the client's, which names an address or a file and never a token, a device secret or a password.
What stays a JSON-RPC error is listed in ADR 0031.

## Trade-offs

One pair of caps for all tools may cut a `describe_schema` of a large source where a per-tool cap could have been larger; the agent sees `truncated` and can ask `describe_table` for one table.
Dropping whole items can return fewer items than would fit in characters, and a single item larger than the bytes cap is never shown; in exchange every item shown is whole.
Every tool that names a source lists the workspace's sources first, one more protocol request per call, so that no tool answers about a source of another workspace.

## Limitations

- No tool pages: an agent cannot ask for the items after a cut; it narrows its question instead, such as `describe_table` or `list_relationships` with `table`.
- `describe_schema` and `describe_table` answer the latest recorded discovery, as ADR 0030 does, so a source changed since is described as discovered; primary keys and unique constraints are not in the graph and not answered.
- Term resolution is lexical only, as in ADR 0030.

## Reversibility

A new tool, a new optional argument, a new result field and a new error code are additive.
Raising a default cap changes no result that was not cut; per-tool caps or a rows cap for the tools that return rows can be added by the milestones that need them.
Renaming or removing a tool, an argument, a field or a code breaks agents and docs/mcp/, and needs a record of its own.

## Evidence

- `crates/noetaxis-cli/src/mcp/tools.rs`: the declarations and calls, with the unit tests `the_tools_are_declared_in_order_with_object_schemas_that_allow_nothing_else`, `arguments_are_refused_with_invalid_arguments_and_absent_ones_are_empty` and `a_table_is_found_exactly_then_without_case_and_else_refused`.
- `crates/noetaxis-cli/src/mcp/bounds.rs`: the caps, with `the_bytes_cap_keeps_the_longest_prefix_that_fits_at_every_size`, which checks every cap from below the fields' size to above the whole answer, `the_items_cap_keeps_the_first_items`, `items_dropped_before_bounding_still_truncate_the_result`, `an_answer_with_no_item_fits_whenever_its_fields_fit`, `an_item_larger_than_the_cap_is_dropped_whole` and `fields_that_alone_exceed_the_bytes_cap_are_result_too_large`.
- `crates/noetaxis-cli/src/mcp/error.rs`: the error shape, with `a_refusal_keeps_the_daemons_code_and_message`, `a_daemon_that_cannot_be_reached_is_daemon_unreachable`, `the_result_is_a_tool_error_with_one_error_object` and `protocol_codes_and_the_servers_own_codes_are_distinct_and_stable`.
- `crates/noetaxis-cli/tests/daemon_mcp.rs`, against a real `noetaxisd`:
  `the_server_completes_the_handshake_lists_its_tools_and_answers_every_tool` (the nine read tools, and since [ADR 0038](0038-mcp-query-tools.md) the two query tools after them, each input schema a valid JSON Schema that refuses an unknown property, checked with `jsonschema`, and a content-checked answer of every tool with `truncated` false);
  `every_tool_is_cut_at_the_items_cap_and_at_the_bytes_cap_and_says_so` (for each of the nine read tools, and the two query tools since ADR 0038, `--max-items 1` answers its first item with `truncated` true, and `--max-bytes` one byte under the whole answer answers a shorter prefix within the cap with `truncated` true);
  `validate_sql_routes_a_read_and_refuses_every_write_without_running_anything` (the route of a `SELECT`, `read_only` for `INSERT`, `UPDATE`, `DELETE` and `DROP` on SQLite and for writes on CSV files, and the workspace's snapshot and the sources' bytes unchanged);
  `verified_knowledge_holds_the_declared_and_approved_items_and_nothing_inferred` (decisions through `noetaxis graph accept` and `graph reject` on the daemon's graph file, the inferred relationship shown by `list_relationships` and absent from the knowledge);
  `daemon_errors_are_tool_errors_and_a_later_call_succeeds` (`unknown_source` for an unknown source and, for every tool, a source of another workspace, `source_not_discovered`, `source_unavailable`, `unknown_table`, `invalid_arguments`, `invalid_request` and `daemon_unreachable`, each a tool error followed by a successful call, and no local token in any answer).
