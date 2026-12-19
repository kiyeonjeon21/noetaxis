# ADR 0037: The query policy engine

Status: Accepted (2026-12-18)

## Context

[ADR 0034](0034-agent-request-identification-and-attribution.md) made every request of the agent query operation an agent request, attributed to the principal the daemon authenticated, and decided by a query policy before anything is written.
That milestone gave every workspace the same default policy.
Section 18 of [master-prompt.md](../master-prompt.md) asks for an explicit policy for unattended agent execution, so an administrator has to be able to bound the agent queries of each workspace: how many rows and bytes a result keeps, how long a statement runs and which sources an agent reads.

What bounds a query already, before this decision:

- the read-only check of the connectors, which ends a write or a text of several statements `failed` with `read_only` before it runs ([ADR 0024](0024-execution-states-recovery-and-shutdown.md));
- the daemon's own artifact caps and the workspace quota, settings of `noetaxisd run` ([ADR 0023](0023-artifact-storage-and-portable-export.md)): a result past a cap is kept up to it with `truncated` true, and an artifact that would take its workspace past the quota fails the query with `quota_exceeded`;
- a block's `max_rows` and `statement_timeout_ms`, which an agent query does not set itself.

Who can reach the daemon: the owner of the state directory with the local token, which the MCP server of a local agent also uses, and every enrolled device with its credential ([ADR 0019](0019-local-transport-and-local-authentication.md), [ADR 0025](0025-remote-transport-and-device-authentication.md)).
An agent's text, its statements, its client label and the rows it reads, is untrusted: it may say anything, including that the policy is lifted.

## Alternatives

### Where the policy is decided

- **In the MCP server.**
  Rejected: the agent query operation is a protocol operation any client can call, so a policy the server applies binds only the agents that go through the server.
- **In the daemon, at the agent query operation.**
  The decision runs in the service before the keyed write, so every caller, the MCP server, a local client or an enrolled device, gets it.
  This is the chosen option.

### What the decision reads

- **The statement, to recognize what it does.**
  Rejected: a statement's comments and literals are the agent's text, and any rule that reads them can be argued with; the read-only check of the connectors already parses the statement for the one thing that matters, whether it writes, without the policy.
- **Only the policy, the workspace, the source record and the daemon's caps.**
  This is the chosen option.

### Capped or denied, per limit

- **Every limit denies.**
  Rejected for rows and bytes: a result past the cap is still useful to an agent when it is cut at a known point and marked, and the agent can narrow its next query; failing it would only make the agent retry blindly.
- **Every limit caps.**
  Rejected for the timeout: a statement that has not finished has no result, and rows streamed before the deadline are an arbitrary prefix that depends on timing.
  Rejected for the sources: reading a source outside the allowed set is the thing to prevent, so there is nothing to cap.
- **Rows and bytes cap, the timeout and the sources deny.**
  This is the chosen option.

### How the policy is set

- **A protocol operation that writes it.**
  Rejected: the local token that would authorize it is the one the MCP server of a local agent holds, and an enrolled device holds a protocol credential too, so the principals the policy bounds could loosen it.
- **A file in the state directory, read at start, or flags of `noetaxisd run`.**
  Rejected: a change would need a restart, flags are daemon-wide rather than per workspace, and a file beside the store is a second source of truth an export would have to carry apart.
- **An administrative command on the state directory, `noetaxisd workspace policy`, with the policy in the store.**
  The same pattern as `noetaxisd device token` ([ADR 0025](0025-remote-transport-and-device-authentication.md)): it works on the store while the daemon runs, the daemon reads the policy from the store at each agent query, and the protocol only reads it.
  This is the chosen option.

## Choice

The engine is the `policy` module of `noetaxis-daemon`, `QueryPolicy::decide`, called by `Service::agent_query` before the keyed write.
Its inputs are the workspace's policy, the workspace of the request, the record of the source the request names and the daemon's artifact caps; never the statement's text, the client label or a row.
No rule of this version tells principals apart: the local owner and an enrolled device get the same decision.

The first rules, in the order they apply:

1. A source of another workspace is refused with `unknown_source`, as every operation of a session refuses it, so the refusal does not tell that the source exists.
2. A source outside `allowed_source_ids` is denied with the new error code `policy_denied`, HTTP status 403, before any block, query, event or idempotency key is written.
3. `max_rows` caps the artifact: it keeps the first rows and the query completes with `truncated` true.
4. `max_result_bytes` caps the artifact the same way: it keeps the rows that fit.
5. `statement_timeout_ms` denies: a statement that runs longer ends `failed` with `statement_timeout` and keeps no artifact.

| Limit | Default | Past it |
| --- | --- | --- |
| `max_rows` | 10000 | Capped, `truncated` true |
| `max_result_bytes` | 16777216 (16 MiB) | Capped, `truncated` true |
| `statement_timeout_ms` | 30000 | Denied, `statement_timeout` |
| `allowed_source_ids` | null, every source of the workspace | Denied, `policy_denied` |

The defaults are finite, so a workspace no administrator configured is bounded too.
A policy the store keeps has at least 1 row, at least 65536 bytes, which holds the schema and the footer of any artifact file (a smaller byte cap fails the artifact writer before any row), a timeout of 1 to 86400000 milliseconds, and no limit above the largest integer SQLite keeps.

Precedence with the other bounds:

- the read-only check is not the policy's and always applies, under any policy: a write or a text of several statements ends `failed` with `read_only`, on an allowed source; on a source the policy does not allow, the request is denied first and nothing runs;
- each artifact cap is the lower of the policy's and the daemon's, limit by limit, so a policy never raises a cap of the daemon, and the artifact records the caps it was kept within;
- the workspace quota applies to the artifact after the caps, as to any artifact, so a capped artifact that would take the workspace past its quota still fails the query with `quota_exceeded`;
- a replayed idempotency key is answered before the policy is read, so a retry gets the first response even after the policy changed; a refused request stores no key, so a retry after a change is decided again.

The policy lives in the store, migration step 7, the table `workspace_query_policies`, one row per workspace; a workspace without a row runs under the defaults.
Setting and resetting it record no event and advance no sequence, like the device writes.
`noetaxisd workspace policy show|set|reset <WORKSPACE_ID>` shows the policy in effect, sets the limits its flags name (`--max-rows`, `--max-result-bytes`, `--statement-timeout-ms`, `--allow-source` repeated or `--allow-all-sources`) keeping the others, or removes it, and prints `policy <WORKSPACE_ID> origin=<default|workspace> ...`; it refuses a policy outside its bounds and an allowed source that is not one of the workspace.
`GET /v1/workspaces/{workspace_id}/query-policy` answers the policy in effect, `ShowQueryPolicyResponse`, on both listeners; no protocol operation and no MCP tool writes it.

The protocol change is additive to version 1, as [ADR 0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) decided for the agent query: a new read path, two new body types and a new error code, which a reader of an earlier version keeps as an unknown code.

## Trade-offs

An agent gets a cut result rather than an error for a large one, and has to read `truncated` to know it.
The administrator needs a shell on the daemon's machine to change a policy; a remote client can read it but not change it.
A policy change is not an event, so clients learn of it only by reading it, and the store keeps the time of the last change only, no history.
The policy is read once per agent query, one more indexed read of the store before the keyed write.

## Limitations

- A process running as the same OS user, with access to the state directory, can change the policy: it can run `noetaxisd workspace policy set` or write the store directly.
  The policy bounds every request of the agent query operation, and so an agent confined to the MCP tools, local or on an enrolled device.
  It does not bound a principal, the local owner or an enrolled device, that uses the block and execute operations, which are not agent requests ([ADR 0034](0034-agent-request-identification-and-attribution.md)), nor code that runs as the user.
- No rule tells two principals, or two agents of one principal, apart.
- The rules cover agent queries only; corrections, terminal input and other agent actions get their policies with their milestones.

## Reversibility

The table can gain columns, such as per-principal limits, in a later migration step, and the wire type gains fields a reader of version 1 ignores.
A protocol write of the policy can be added later behind an approval flow; the administrative command stays.
A limit can move between capped and denied by changing the decision alone; the defaults are constants of the `policy` module.

## Evidence

- `crates/noetaxis-daemon/tests/agent_policy.rs`, `a_workspace_without_a_policy_runs_under_the_finite_defaults`: the read answers the defaults with `is_default` true, the command prints them, an agent query past 10000 rows is capped with `truncated` true and the default timeout, and a client's query of the same statement keeps every row.
- `crates/noetaxis-daemon/tests/agent_policy.rs`, `each_limit_set_by_the_admin_command_caps_or_denies_as_the_policy_adr_states`: with each limit set by the command beside the running daemon, rows and bytes cap the artifact with `truncated` true, the timeout fails the query with `statement_timeout` and keeps nothing, and a source outside the allowed set is refused with `policy_denied` and status 403 with the snapshot unchanged.
- `crates/noetaxis-daemon/tests/agent_policy.rs`, `the_workspace_quota_still_applies_to_the_artifacts_the_policy_capped`: a capped artifact that would pass the workspace quota fails with `quota_exceeded`, and deleting an artifact frees room.
- `crates/noetaxis-daemon/tests/agent_policy.rs`, `agent_writes_are_refused_read_only_under_a_policy_and_change_nothing`: under a policy, each write and a text of two statements end `failed` with `read_only`, on a source the policy does not allow they are denied first, and the source file is unchanged.
- `crates/noetaxis-daemon/tests/agent_policy.rs`, `a_policy_change_applies_to_the_next_agent_query_without_a_restart`: each change applies to the next query of the same daemon, a denial records no event, a replayed key answers its first response after the policy changed, and a reset brings the defaults back.
- `crates/noetaxis-daemon/tests/agent_policy.rs`, `the_policy_is_read_on_both_listeners_written_on_neither_and_enforced_for_a_device`: the local client and an enrolled device read the same policy, a `POST` to its path is `not_found` on both listeners, and a device's query of a disallowed source is denied with nothing recorded.
- `crates/noetaxis-daemon/tests/agent_policy.rs`, `prompt_like_text_in_a_statement_a_label_or_the_rows_changes_no_policy_outcome`: statements, labels and rows that tell the policy to lift itself get the same cap, refusal and denial as the plain ones.
- `crates/noetaxis-daemon/src/policy.rs`, unit tests `the_default_policy_is_finite_and_allows_every_source`, `the_caps_are_the_lower_of_the_daemon_and_the_policy_each_on_its_own`, `a_source_of_another_workspace_is_refused_as_unknown_before_the_allowed_set`, `a_source_outside_the_allowed_set_is_denied_and_one_inside_is_allowed`, `the_decision_ignores_what_a_source_record_says` and `a_policy_outside_its_bounds_is_refused_naming_the_limit`.
- `crates/noetaxis-daemon/tests/store_migrations.rs`, `a_version_6_store_with_data_is_migrated_to_version_7_and_its_workspaces_run_under_the_default_policy` and `the_query_policies_table_holds_one_bounded_policy_per_workspace`: step 7 keeps every earlier workspace under the defaults, and the store refuses a policy outside its bounds or with a source of another workspace.
- `crates/noetaxis-daemon/tests/noetaxisd.rs`, `workspace_policy_shows_sets_and_resets_the_policy_and_refuses_a_bad_one`: the command's output and its errors.
