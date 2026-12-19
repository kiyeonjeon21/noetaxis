# ADR 0039: Policy and approvals

Status: Accepted (2026-12-19)

## Context

Section 18 of [master-prompt.md](../master-prompt.md) asks for an explicit policy for unattended agent execution and for approvals, so a person decides what an agent may not do alone.
[ADR 0037](0037-query-policy-engine.md) gave the daemon a policy for agent queries, which caps or denies and never asks anyone, and left "corrections, terminal input and other agent actions" to their milestones.
This milestone adds the first action that asks: an agent connected over MCP proposes a semantic correction, a verdict on one relationship of a source's graph, and only a person's decision changes the graph.

What the system already has, before this decision:

- one path that writes `approved` in a graph, `GraphStore::decide`, which reaches the store's private `approve`, used by `noetaxis graph accept` and `graph reject` and by the imports ([ADR 0014](0014-knowledge-status-and-revision-semantics.md));
- one graph file per discovered source in the daemon's state directory, written under the source's lock, with the graph written before the store event and the crash window of that order ([ADR 0022](0022-workspace-graph-location.md));
- two principals the daemon authenticates: the local owner, a client of the loopback listener with the local token, and an enrolled device on the TLS remote listener, refused with `device_revoked` once revoked ([ADR 0019](0019-local-transport-and-local-authentication.md), [ADR 0025](0025-remote-transport-and-device-authentication.md));
- agent requests, whose attribution names the principal the listener authenticated and never a body value, with the client label kept as reported by the client ([ADR 0034](0034-agent-request-identification-and-attribution.md));
- `noetaxis mcp`, which reaches the daemon as the local owner, with the same local token a person's `noetaxis daemon` uses, or as an enrolled device ([ADR 0031](0031-mcp-server-placement-and-transport.md), [ADR 0032](0032-mcp-agent-identity-and-attribution.md));
- administrative commands on the state directory, `noetaxisd workspace policy` and `noetaxisd device`, which no protocol client reaches ([ADR 0037](0037-query-policy-engine.md)).

Later milestones add the Claude Code adapter, whose permission requests need an allow list, and terminal blocks, whose remote input needs a grant per device.
Their rules belong to the same policy, so this milestone stores and decides them, and leaves enforcing them to those milestones.

## Alternatives

### The outcomes of the policy

- **Two outcomes, allow and deny, as the query policy has.**
  Rejected: a correction is neither safe to allow unattended nor wrong to ask for, so the policy needs a third answer that defers to a person.
- **Allow, deny and needs approval.**
  This is the chosen option.

### What the decision reads

- **The request's text, such as the agent's reason or the relationship's key, to recognize a harmless correction.**
  Rejected: the reason is the agent's text and any rule that reads it can be argued with, as ADR 0037 found for statements.
- **The policy, the kind of action and the principal only.**
  This is the chosen option.

### Who decides

- **The proposing agent's MCP server, through a tool that answers approvals.**
  Rejected: the agent would settle its own proposal, which is what an approval exists to prevent.
- **Any principal the daemon authenticates, the local owner or an enrolled device that is not revoked, through a protocol operation, with the decider taken from the listener.**
  This is the chosen option.
  A person answers with `noetaxis daemon approval` on the daemon's machine or on an enrolled device, such as a phone, and the MCP server offers no answering tool.

### When no one decides

- **The approval waits forever.**
  Rejected: the agent's call and the person's list would hold it without end, and an agent would retry blindly.
- **The timeout approves.**
  Rejected: silence would become consent, and an unattended daemon would apply every proposal.
- **The timeout denies.**
  This is the chosen option.

### Where an approval lives

- **In memory of the daemon, with the agent's call.**
  Rejected: a restart would lose what a person was asked, and no other client could list it.
- **In the workspace store, with an event for each transition.**
  This is the chosen option: every attached client sees it, and a restart keeps it.

### How a decision is made idempotent

- **An idempotency key on the decision, as on every other mutating request.**
  Rejected: a decision has a natural rule, an approval settles once, and a key would let the same principal send another decision under another key and be answered differently.
- **The decision's own rule: the same decision on a settled approval answers it unchanged, and the other one is refused.**
  This is the chosen option.

### How the approval settings are set

- **A protocol operation.**
  Rejected for the reason of ADR 0037: the local token and the device credentials are what the agents hold, so the principals the settings bound could loosen them, such as lengthening the time a proposal waits or widening the tools allowed without an approval.
- **An administrative command on the state directory, with the settings in the store.**
  This is the chosen option, as for the query policy.

## Choice

### The policy engine

`ApprovalPolicy::decide` in `crates/noetaxis-daemon/src/policy/approvals.rs` answers one `Outcome`, `Allow`, `Deny` or `NeedsApproval`, for an `ActionKind` asked for by a `PolicyPrincipal`.
Its inputs are the workspace's approval policy, the kind of action and the principal, and nothing else: never a reason, a statement, a label, a row or any other text a request carries.
The one text it compares is a Claude Code tool's name, for exact equality with a name of the allow list.

| Action | Outcome |
| --- | --- |
| `SemanticCorrection` | `NeedsApproval`, under every configuration and for every principal |
| `ClaudeCodeTool { tool }` | `Allow` when the workspace's allow list names the tool exactly, else `NeedsApproval` |
| `TerminalInput` | `Allow` for the local owner and for a device holding the grant, else `Deny` |

`PolicyPrincipal` is `LocalOwner` or `Device { holds_terminal_input_grant }`, built from the device's store record by `PolicyPrincipal::device`, which holds the grant only while the record holds one and the device is not revoked.

### Per-workspace configuration

Each workspace has one approval policy; a workspace without one runs under `ApprovalPolicy::DEFAULT`.

| Setting | Default | Bounds |
| --- | --- | --- |
| `timeout_ms`, how long an approval waits before its timeout denies it | 300000 (5 minutes) | 100 to 86400000 (one day) |
| `claude_code_allowed_tools`, the Claude Code tools allowed without an approval | empty | at most 64 distinct names, each 1 to 128 ASCII letters, digits, `_`, `-` and `.` |

The defaults are safe: every Claude Code tool needs an approval, and no approval waits longer than 5 minutes unless an administrator says so.
The policy lives in the store, migration step 8, the table `workspace_approval_policies`; setting and resetting it record no event and advance no sequence, like the query policy's writes.
Only `noetaxisd workspace approvals show|set|reset <WORKSPACE_ID>` writes it, on the state directory and also beside a running daemon, for the reason ADR 0037 gives: the principals the settings bound hold the protocol credentials.
`set` takes `--timeout-ms <N>` and `--allow-tool <NAME>`, repeated, which together replace the allow list, or `--no-allowed-tools`, keeps the other setting, and refuses settings outside their bounds; each command prints `approvals <WORKSPACE_ID> origin=<default|workspace> timeout_ms=<N> claude_code_tools=<none|NAME,...>`.
The protocol reads it with `GET /v1/workspaces/{workspace_id}/approval-policy` on both listeners and writes it on neither, and the daemon reads it at each proposal, so a change applies to the next proposal without a restart while an approval keeps the deadline it was requested with.

A semantic correction needs an approval under every configuration: no setting, value or principal changes that outcome, and the service would refuse a correction the policy denied with `policy_denied` and never applies one the policy allowed without a decision.

### The rules later milestones enforce

The Claude Code allow list above and the terminal input grant are rule surface this milestone stores, shows and decides, and the Claude Code adapter and terminal blocks of later milestones enforce.
The grant belongs to a device, not to a workspace: migration step 8 adds `devices.terminal_input_granted_at`, `NULL` for no grant, as for every device of an earlier version.
`noetaxisd device grant-terminal-input <DEVICE_ID>` grants it, keeping the first grant time, `noetaxisd device revoke-terminal-input <DEVICE_ID>` clears it, both print `ok <DEVICE_ID>` and refuse an unknown device, and `noetaxisd device list` prints `device <id> enrolled=<ms> revoked=<ms|-> terminal_input=<granted|none> name=<name>`, `none` for a revoked device whatever its column holds.
No protocol operation changes a grant.

### The approval entity

An approval, `Approval` in the protocol and in `crates/noetaxis-daemon/src/store/approvals.rs`, holds its `apr_` ID, its workspace and session, its requester, an attribution of kind `agent` with the authenticated principal, the block it belongs to or null, its action, its state, its decider, and when it was requested, when it expires and when it was decided.
Version 1 defines one action, `semantic_correction`, with `source_id`, `relationship_key`, `verdict` (`accepted` or `rejected`) and the agent's optional `reason`, at most 1024 bytes without a control character.

Approval IDs have the 26-character body of every daemon ID but are not minted through `minted_ids`: the `kind` check of that ledger, from migration step 1, cannot be widened in a migration, since rebuilding the table fails the foreign keys of every table that references it.
The `approvals` table is their ledger instead: a trigger refuses deleting a row, so an `apr_` ID is never minted twice, and a mint that draws an ID the table holds draws again.

Its state machine:

| From | To | Who | Event |
| --- | --- | --- | --- |
| (none) | `pending` | a correction proposal | `approval.requested` |
| `pending` | `approved` | an `approve` decision of the local owner or an enrolled device | `approval.approved` |
| `pending` | `denied` | a `deny` decision of the local owner or an enrolled device, or the timeout | `approval.denied` |

An approval moves exactly once and never leaves the state it moved to.
Each transition is one `BEGIN IMMEDIATE` transaction that writes the approval and its one event, with the payload `{"approval": ...}`, the approval after the transition; a proposal is a keyed write, so its idempotency key commits in the same transaction.
The move to a settled state is an `UPDATE` of the pending row only, so of two decisions that race, in this process or another, exactly one moves it.
Triggers refuse any change of a settled row and any change of what was requested, and a `CHECK` refuses an approved row whose decider is the timeout.
The decider is `{"kind": "local_owner"}`, `{"kind": "device", "device_id": "dev_..."}` or `{"kind": "timeout"}`.

### Idempotency and refusals

A decision, `POST /v1/approvals/{approval_id}/decide` with `{"decision": "approve"}` or `{"decision": "deny"}`, takes no idempotency key:

- the same decision on a settled approval answers the approval as it stands with `seq` null, records no event and calls no graph;
- the other decision on a settled approval is refused with the new error code `approval_settled`, HTTP status 409, and changes nothing;
- a decision on an approval no one has is `unknown_approval`, 404.

A proposal, `POST /v1/sessions/{session_id}/correction-proposals`, takes an idempotency key whose fingerprint holds the principal and the body, so a retry answers the first response and creates nothing, and the same key with another body or from another principal is `idempotency_key_reused`.
Before anything is written, a proposal is refused with `session_closed`, `unknown_source` for a source of another workspace as for an unknown one, `source_not_discovered`, or the new code `unknown_relationship`, 404, unless the latest view of the source's graph holds exactly one relationship with the key; the graph is read under the source's lock, off the async worker threads, and never written.

### Who decides

A decision comes from the local owner or from an enrolled device that is not revoked, through the same route on both listeners.
The decider the daemon records is the principal the listener authenticated, never a body value: a body field that names a decider is an unknown field and is ignored.
A revoked device's decision never reaches the route: the device check refuses it with `device_revoked`, and the approval stays as it was.
No rule tells deciders apart: any enrolled device decides an approval of any workspace, as it reads every workspace.

`noetaxis mcp` offers `propose_semantic_correction`, which requests an approval, and no tool that lists, shows, approves or denies one, and the proposal takes no decision, so the agent that proposed cannot settle its proposal through the server.

### The limit of the local token

A local agent's MCP server uses the local token, the same credential a person's `noetaxis daemon` uses, and an agent runtime that runs commands as the owner's user can read it and answer an approval outside the server, with `noetaxis daemon approval approve` or the protocol; an agent on an enrolled device holds that device's credential the same way.
The daemon then records the local owner, or the device, as the decider, as it would for the person.
What mitigates it now:

- the MCP server offers no answering tool, so an agent confined to the MCP tools cannot answer;
- the decider and the decision time are recorded on the approval and in its event, and the graph records the decider with the approval;
- every request and every decision is an event that every attached client receives, so a person following the workspace sees a decision they did not make.

Telling an agent apart from the person who holds the same credential needs an identity of its own for an agent, which [ADR 0032](0032-mcp-agent-identity-and-attribution.md) and [ADR 0034](0034-agent-request-identification-and-attribution.md) leave out.

### The timeout

An approval expires its workspace's `timeout_ms` after it was requested, `expires_at`.
Each pending approval has a timer task that, at `expires_at`, denies it with the decider `timeout` and its `approval.denied` event, unless a decision settled it first.
Decisions and timeouts settle approvals one at a time under one lock of the service, and a decision first denies a pending approval whose `expires_at` has come, so a decision that arrives at or after the deadline finds it denied: the same `deny` is answered unchanged and an `approve` is `approval_settled`.
A decision taken before the deadline holds the lock through its graph write and commits after it, and the timeout, which waits on the same lock, then finds the approval settled.
The timeout only ever denies: the store refuses an approval by the timeout with `StoreError::TimeoutNeverApproves`, and the table refuses such a row.

### Restart

On SIGTERM or SIGINT the timer tasks end without settling anything, so every pending approval stays pending.
When `noetaxisd run` starts, after the store opens and before it serves, `Service::resume_approvals` denies by its timeout every pending approval whose `expires_at` passed while no daemon ran, with one `approval.denied` event each, and arms the timer of every other one with its original `expires_at`, so it stays answerable until then.
A restart, a shutdown, a timeout or an error never approves: nothing but an `approve` decision does.
A settled approval keeps its state, decider and times, and its events keep their sequence numbers, as every event does across a restart.

### What a semantic correction is and its path to the graph

A semantic correction is a verdict, `accepted` or `rejected`, on one relationship of a discovered source's graph, named by its relationship key `from_table.from_column->to_table.to_column` as `list_relationships` and the source graph give it.
No other correction exists in this version: entities, measures and glossary terms are not corrected.

An `approve` of a pending correction:

1. takes the lock of the source, as discovery and removal do, and reads the source's record, refusing a removed source or one of another workspace with `unknown_source`;
2. off the async worker threads, opens the graph file with `GraphStore::open_existing` and records the verdict with `GraphStore::decide`, the one path of ADR 0014 that writes `approved`, at the current time, recorded by the decider and the approval, `local-owner via apr_...` or `device:dev_... via apr_...`;
3. only after the graph write succeeded, commits the approval `approved` with its `approval.approved` event, and raises the advanced signal.

A `deny` never opens the graph.
No new code path writes `approved`: the daemon calls `GraphStore::decide`, and the core's private `approve` keeps `decide` as its only caller outside the imports.

The graph is written before the store, the order of [ADR 0022](0022-workspace-graph-location.md): every `approval.approved` event names a decision the graph holds.
Its crash window: when the daemon stops between the graph write and the store commit, the graph holds the verdict and the approval is still pending.
A later `approve` finds a decision recorded for the approval, by the `via apr_...` suffix of its `recorded_by`, does not record it again and commits `approved`; a later `deny` or the timeout commits `denied`, and the verdict stays in the graph beside a denied approval, a decision the graph's own history shows and a person can reverse with another decision.

A graph that refuses the verdict at decision time, because the source was removed or its latest discovery no longer holds exactly one relationship with the key, is answered with `unknown_source` or `unknown_relationship`, and the approval stays pending until another decision or its timeout.

### The protocol change

The change is additive to version 1, as [ADR 0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) decided for the agent query: five new paths (`correction-proposals`, the approvals of a workspace with `?state=pending`, an approval, its `decide` and the approval policy), new body and record types, three new event types, `approval.requested`, `approval.approved` and `approval.denied`, which a reader of an earlier version skips as unknown, and three new error codes, `unknown_approval`, `approval_settled` and `unknown_relationship`, which it keeps as unknown codes.
The snapshot does not change: a client reads approvals with the list operation and follows their events.
[docs/protocol/v1.md](../protocol/v1.md), "Approvals", documents each with examples.

### The clients

`noetaxis daemon approval list <WORKSPACE_ID> [--pending]`, `show <APPROVAL_ID>`, `approve <APPROVAL_ID>`, `deny <APPROVAL_ID>` and `watch <WORKSPACE_ID> [--after <SEQ>]` work as a local client and with `--device`, and print each approval as one line, `approval <ID> state=... action=semantic_correction source=... key=... verdict=... requester=... requested=... expires=... decided=<MS|-> decided_by=<...|->`, with the agent's reason last.
`propose_semantic_correction` sends one proposal with the agent's idempotency key, then reads the approval with pauses from 10 to 250 milliseconds, as `execute_query` reads a query, for at most the approval's own timeout and 5 seconds (`APPROVAL_WAIT_MARGIN`), and answers `approved`, `denied` or `timed_out` with the decider; a denial and the timeout are answers, not tool errors, and an approval still pending past the wait is the tool error `approval_still_pending`.
[docs/mcp/tools.md](../mcp/tools.md) documents the tool with its schema.

## Trade-offs

A person has to answer each correction, and an unattended workspace denies every one after its timeout.
An agent's call can wait up to the approval timeout, 5 minutes by default, longer than many MCP clients wait for a tool call; a client that stops waiting calls again with the same key and reaches the same approval.
The MCP tool reads the approval by polling, one small request each pause, instead of holding a WebSocket per call.
Each pending approval holds one sleeping task until its deadline.
A decision takes no idempotency key, so the protocol has one mutating operation whose retry rule differs from the others, documented with it.
The approval settings are not events, and only an administrator with a shell on the daemon's machine changes them.

## Limitations

- An agent that holds the local token or a device credential and runs commands can decide its own proposal outside the MCP server, and is then recorded as the local owner or the device ("The limit of the local token").
- A process of the owner's user can change the approval settings or a grant with the administrative commands, or write the store directly.
- Any enrolled device can decide any approval of any workspace; there are no per-device or per-workspace deciders.
- A crash between the graph write and the store commit can leave a verdict in the graph beside an approval a later `deny` or timeout denies ("What a semantic correction is and its path to the graph").
- The only action that needs approval in this version is a semantic correction; the Claude Code allow list and the terminal input grant are decided but enforced by no request until the Claude Code adapter and terminal blocks.
- The reason is the agent's text, shown to the person; it may try to persuade, and nothing checks it but its length and its control characters.

## Reversibility

The approval table, the policy table and the grant column are migration step 8; a later step can add columns, such as per-workspace deciders, and the wire types gain fields a reader of version 1 ignores.
A new action kind is a new `ActionKind` and a new `action` kind on the wire, which a reader of version 1 parses as unknown.
The defaults and bounds are constants of `src/policy/approvals.rs`.
A protocol write of the settings can be added later behind an approval of its own; the administrative command stays.
Adding an idempotency key to the decision later would be additive, since the decision's own rule already answers a repeat.

## Evidence

Each test below exists under `crates/`, checked with `grep -rn 'fn <name>' crates`.

- AC-1, an approval written through `GraphStore::decide` with the decider recorded:
  `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`, `an_approved_correction_is_written_only_after_the_approval`, which drives `propose_semantic_correction` with the scripted rmcp client against a real `noetaxisd`, finds the approval pending and the verified knowledge without a decision for the key, approves it with `noetaxis daemon approval approve` as a second client, and reads `approved` with the verdict and `local-owner via apr_...`;
  `crates/noetaxis-daemon/tests/approvals.rs`, `a_proposal_creates_a_pending_approval_and_writes_nothing_to_the_graph` and `an_approved_proposal_is_decided_through_the_graph_store_with_the_decider_recorded`;
  unit test `service::approvals::tests::a_decision_in_the_graph_names_its_decider_and_its_approval` in `crates/noetaxis-daemon/src/service/approvals.rs`.
- AC-2, a denied proposal leaves the graph unchanged:
  `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`, `a_denied_correction_returns_denied_and_leaves_the_graph_unchanged` and `an_unanswered_correction_is_denied_by_timeout`, which compare the relationships and the verified knowledge before the proposal and after the denial;
  `crates/noetaxis-daemon/tests/approvals.rs`, `a_denied_proposal_leaves_the_graph_unchanged`.
- AC-3, a remote device's decision unblocks the waiting call at once:
  `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`, `a_remote_device_approval_unblocks_the_waiting_call_at_once`, under a ten-minute approval timeout, with the device ID as the decider;
  `crates/noetaxis-daemon/tests/approvals_remote.rs`, `a_device_decides_an_approval_and_is_recorded_as_the_decider`.
- AC-4, the timeout denies:
  `crates/noetaxis-daemon/tests/approvals.rs`, `an_unanswered_approval_is_denied_by_timeout_and_the_graph_is_unchanged`, with a short timeout set by `noetaxisd workspace approvals set`;
  `crates/noetaxis-daemon/tests/store.rs`, `the_timeout_never_approves`;
  `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`, `an_unanswered_correction_is_denied_by_timeout`.
- AC-5, decision semantics:
  `crates/noetaxis-daemon/tests/approvals.rs`, `repeating_the_same_decision_answers_the_same_record_and_adds_no_event` and `a_different_second_decision_is_refused_and_changes_nothing`;
  `crates/noetaxis-daemon/tests/approvals_remote.rs`, `a_revoked_device_cannot_decide_and_the_approval_is_unchanged`;
  `crates/noetaxis-daemon/tests/store.rs`, `an_approval_settles_once_and_a_repeat_or_another_decision_changes_nothing`;
  unit tests `service::approvals::tests::a_settled_approval_answers_the_same_decision_and_refuses_the_other` and `service::approvals::tests::the_decider_is_the_authenticated_principal`.
- AC-6, approvals across a restart:
  `crates/noetaxis-daemon/tests/recovery.rs`, `approvals_and_their_events_survive_a_restart`;
  `crates/noetaxis-daemon/tests/store.rs`, `approvals_and_their_decisions_are_read_back_after_a_reopen` and `pending_approvals_of_every_workspace_are_listed_by_expiry`;
  `crates/noetaxis-daemon/tests/store_migrations.rs`, `a_version_7_store_with_data_is_migrated_to_version_8_with_its_data_intact` and `the_approvals_table_keeps_each_request_and_settles_it_once`.
- AC-7, the terminal input grant:
  `crates/noetaxis-daemon/tests/devices_admin.rs`, `the_terminal_input_grant_is_granted_revoked_and_listed` and `granting_terminal_input_to_an_unknown_device_is_refused`;
  `crates/noetaxis-daemon/tests/store_devices.rs`, `the_terminal_input_grant_is_kept_from_its_first_time_until_revoked`, `a_revoked_device_holds_no_terminal_input_grant` and `granting_or_revoking_terminal_input_of_an_unknown_device_is_refused_and_changes_nothing`;
  unit test `control::tests::device_lines_print_as_documented` in `crates/noetaxis-daemon/src/control.rs`.
- AC-8, the policy engine and its settings:
  unit tests in `crates/noetaxis-daemon/src/policy/approvals.rs`, `the_default_policy_waits_five_minutes_and_allows_no_tool`, `a_semantic_correction_needs_approval_under_every_configuration`, `a_claude_code_tool_is_allowed_only_when_the_allow_list_names_it`, `terminal_input_is_allowed_for_the_local_owner_and_a_granted_device_and_denied_otherwise`, `a_device_principal_holds_the_grant_only_while_granted_and_not_revoked`, `a_policy_outside_its_bounds_is_refused_naming_the_setting` and `the_line_names_the_workspace_the_origin_the_timeout_and_the_tools`;
  `crates/noetaxis-daemon/tests/approval_policy.rs`, `terminal_input_from_a_device_follows_its_grant_and_its_revocation` and `corrections_need_approval_and_tools_follow_the_stored_allow_list`;
  `crates/noetaxis-daemon/tests/noetaxisd.rs`, `workspace_approvals_shows_sets_and_resets_the_settings_and_refuses_a_bad_one`, which also checks the help of `noetaxisd workspace approvals`;
  `crates/noetaxis-daemon/tests/approvals.rs`, `the_approval_policy_is_read_and_never_written_by_the_protocol`.
- AC-9, the approval commands of `noetaxis daemon`:
  `crates/noetaxis-cli/tests/daemon_approval.rs`, `the_help_lists_the_approval_commands_and_their_line`, `the_approval_commands_list_show_and_answer_a_pending_approval`, `a_device_lists_and_answers_an_approval_with_its_credential_file` and `watch_prints_approval_events_as_they_happen`;
  unit tests `daemon_client::tests::an_approval_prints_as_one_line_with_its_decider_and_its_reason_last_escaped` and `daemon_client::tests::watching_prints_only_the_approval_events_each_with_its_approval_line` in `crates/noetaxis-cli/src/daemon_client.rs`.
- No answering MCP tool:
  `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`, `the_server_offers_no_tool_that_answers_an_approval`;
  `crates/noetaxis-cli/tests/daemon_mcp.rs`, `the_server_completes_the_handshake_lists_its_tools_and_answers_every_tool`, which lists the twelve tools in order.
- The MCP tool's refusals, retries and wait:
  `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`, `a_refused_proposal_is_a_readable_tool_error` and `a_retry_with_the_same_idempotency_key_reaches_the_same_approval`;
  unit tests `mcp::tools::tests::correction_arguments_are_checked_before_anything_is_asked`, `mcp::tools::tests::an_approval_is_waited_for_until_it_is_settled_or_the_wait_ends` and `mcp::tools::tests::the_wait_outlasts_the_approvals_own_timeout` in `crates/noetaxis-cli/src/mcp/tools.rs`.
- The daemon's other approval tests:
  `crates/noetaxis-daemon/tests/approvals.rs`, `proposals_naming_a_foreign_undiscovered_or_unknown_target_are_refused_before_any_approval`, `approval_events_reach_every_attached_client` and `no_secret_appears_in_an_approval_record_or_event`;
  `crates/noetaxis-daemon/tests/store.rs`, `an_approval_is_requested_pending_with_its_one_event_and_a_retry_records_neither_again`, `an_approval_write_failed_before_its_commit_leaves_neither_the_change_nor_its_event` and `an_approval_needs_an_open_session_and_a_block_of_its_workspace`;
  unit test `transport::http::tests::a_list_of_approvals_is_narrowed_by_state_pending_only` in `crates/noetaxis-daemon/src/transport/http.rs`.
- The additive protocol change:
  unit tests `error::tests::approval_codes_have_their_wire_names_and_differ_from_internal`, `event::tests::a_timeout_denial_is_an_approval_denied_event_whose_approval_names_the_timeout`, `message::tests::approval_bodies_round_trip_and_ignore_unknown_fields`, `message::tests::approval_kinds_this_crate_does_not_know_are_kept_as_unknown` and `message::tests::approval_states_decisions_and_verdicts_have_their_wire_names` in `crates/noetaxis-protocol/src`;
  `crates/noetaxis-protocol/tests/doc_completeness.rs`, `version_1_document_names_every_error_code_event_type_close_code_stream_message_and_path`, and `crates/noetaxis-protocol/tests/doc_examples.rs`, which parses every example of docs/protocol/;
  `crates/noetaxis-cli/tests/daemon_mcp_docs.rs`, `docs_mcp_documents_every_declared_tool_with_its_exact_schema_and_a_valid_example` and `every_example_call_answers_a_result_with_the_documented_fields`.
