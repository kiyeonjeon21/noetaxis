# Cross-device tests

This document maps each cross-device case of scope section 9 to the test that covers it.
Every named test starts the real `noetaxisd` binary through the shared helpers of `crates/noetaxis-daemon/tests/daemon_support/` and talks to it over real sockets, the local listener over TCP and the remote listener over TLS pinned to the daemon's certificate.
Each test runs its own daemon on its own state directory under `CARGO_TARGET_TMPDIR`, on ports the operating system chose, and waits on states, events, responses and exits, never on a fixed sleep.
The cases no other test binary covered in full are in `crates/noetaxis-daemon/tests/cross_device.rs`; the others are cited from the test binary of their feature.
The documentation comment of each named test states its case and the same label as this table.

A label says what a case proves.
"State recovery" means the state a client sees survives the event of the case, and a client gets it back by attaching, replaying from a cursor or reading again.
"Continuation of running work" means work a client started keeps running and completes while no client is attached, and a later client reads its result.

| Case | Test file | Test function | Label |
| --- | --- | --- | --- |
| Client disconnect during a query | `crates/noetaxis-daemon/tests/cross_device.rs` | `a_query_whose_client_disconnects_while_it_runs_completes_and_a_new_connection_reads_it` | continuation of running work |
| Reattachment by session ID from a second client | `crates/noetaxis-daemon/tests/cross_device.rs` | `a_device_reattaches_by_session_id_over_tls_and_sees_the_snapshot_the_first_client_sees` | state recovery |
| Replay from a cursor | `crates/noetaxis-daemon/tests/events.rs` | `a_cursor_yields_exactly_the_later_events_in_order_and_the_latest_cursor_only_live_ones` | state recovery |
| Duplicate handling | `crates/noetaxis-daemon/tests/cross_device.rs` | `a_client_applying_by_sequence_number_skips_an_overlapping_replay_and_equals_a_full_one` and `a_mutation_retried_with_its_idempotency_key_answers_the_first_response_and_changes_state_once` | state recovery |
| Network interruption without a close frame | `crates/noetaxis-daemon/tests/cross_device.rs` | `a_stream_severed_without_a_close_frame_resumes_from_its_cursor_with_every_later_event_once` | state recovery |
| Slow client | `crates/noetaxis-daemon/tests/events.rs` | `a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up` | state recovery |
| Multiple attached clients | `crates/noetaxis-daemon/tests/cross_device.rs` | `a_local_client_and_a_device_on_one_workspace_record_the_same_events_as_a_replay` | state recovery |
| Large artifact by pages | `crates/noetaxis-daemon/tests/artifacts.rs` | `a_large_result_read_by_pages_smaller_than_the_artifact_equals_the_direct_result` | state recovery |
| Revoked device (also mid-connection) | `crates/noetaxis-daemon/tests/remote_revocation.rs` | `a_device_revoked_by_the_administrative_command_loses_its_stream_and_its_requests` and `a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests` | state recovery |
| Expired enrollment token | `crates/noetaxis-daemon/tests/remote.rs` | `a_used_an_expired_or_an_invalid_token_is_refused_with_its_code_and_enrolls_nothing` | state recovery |
| Reused enrollment token | `crates/noetaxis-daemon/tests/remote.rs` | `a_used_an_expired_or_an_invalid_token_is_refused_with_its_code_and_enrolls_nothing` | state recovery |
| Graceful restart | `crates/noetaxis-daemon/tests/cross_device.rs` | `a_graceful_restart_during_a_query_keeps_ids_artifacts_and_events_and_interrupts_it_once` | state recovery |
| `kill -9` restart | `crates/noetaxis-daemon/tests/recovery.rs` | `a_query_running_at_sigkill_is_interrupted_once_at_the_next_start_and_never_run_again` | state recovery |
| Execution host restart: not executable in CI, covered only by the `kill -9` restart test plus the `synchronous` reasoning of [ADR 0017](decisions/0017-workspace-store-and-state-directory.md) ("Synchronous", "Limitations"); host power loss is not verified | `crates/noetaxis-daemon/tests/recovery.rs` | `a_query_running_at_sigkill_is_interrupted_once_at_the_next_start_and_never_run_again` | state recovery |

A restart of the execution host cannot run in CI, because the test would have to reboot the machine it runs on.
The `kill -9` restart test shows that what the daemon acknowledged survives the end of its process without a shutdown, and [ADR 0017](decisions/0017-workspace-store-and-state-directory.md) records why an acknowledged commit does not wait for a checkpoint: the store sets `synchronous` to `FULL`, so every commit syncs the WAL before it returns.
That a committed transaction survives a host power loss is not verified, on either platform, as the "Synchronous" and "Limitations" sections of that ADR say.

`cargo test -p noetaxis-daemon --test cross_device` runs the cases of `cross_device.rs` alone.
The end-to-end companion of this suite is the vertical slice test, `crates/noetaxis-cli/tests/daemon_slice.rs`, which drives two `noetaxis daemon` clients, one local and one enrolled device over TLS, against one `noetaxisd`.

## Terminal blocks

The persistent Terminal blocks Phase 5 delivered ([ADR 0040](decisions/0040-persistent-terminal-blocks.md)) add the cases below, with the same two labels and under the same rules: each test starts its own `noetaxisd`, drives terminals over the protocol on the local listener or, for an enrolled device, on the TLS remote listener, and waits on output offsets, screens, states, events and exits, never on a fixed sleep.
The documentation comment of each test names its case after `Cross-device case:` and its label after `Section 9 label:`.

| Case | Test file | Test function | Label |
| --- | --- | --- | --- |
| Exact screen after disconnect | `crates/noetaxis-daemon/tests/terminals.rs` | `a_second_client_restores_the_exact_screen_after_the_first_disconnected` | state recovery |
| Exact screen after disconnect, on an enrolled device over TLS | `crates/noetaxis-daemon/tests/terminals_remote.rs` | `a_device_restores_the_exact_screen_after_the_first_client_disconnected` | state recovery |
| Identical output on two clients | `crates/noetaxis-daemon/tests/terminals.rs` | `two_attached_clients_receive_identical_bytes` | continuation of running work |
| Snapshot plus stream | `crates/noetaxis-daemon/tests/terminals.rs` | `a_snapshot_taken_mid_output_and_the_stream_from_its_offset_end_at_the_terminals_screen` | state recovery |
| Slow terminal client | `crates/noetaxis-daemon/tests/terminals.rs` | `a_client_that_does_not_keep_up_is_told_to_take_a_new_snapshot` | state recovery |
| Resize | `crates/noetaxis-daemon/tests/terminals.rs` | `a_resize_reaches_the_process_and_the_next_snapshot` | continuation of running work |
| Resize from two clients | `crates/noetaxis-daemon/tests/terminals.rs` | `the_last_resize_of_two_clients_wins` | continuation of running work |
| Input arbitration | `crates/noetaxis-daemon/tests/terminals.rs` | `two_clients_inputs_each_arrive_whole` | continuation of running work |
| Bounded scrollback | `crates/noetaxis-daemon/tests/terminals.rs` | `a_small_scrollback_cap_keeps_the_newest_history_and_bounds_the_files` | state recovery |
| Process exit | `crates/noetaxis-daemon/tests/terminals.rs` | `an_exit_by_code_and_by_signal_is_recorded_and_the_final_screen_stays_readable` | state recovery |
| Terminal output is never a structured result | `crates/noetaxis-daemon/tests/terminals.rs` | `output_shaped_like_results_and_events_creates_nothing_but_terminal_events` | continuation of running work |
| `kill -9` restart with a running terminal | `crates/noetaxis-daemon/tests/terminals_recovery.rs` | `kill_9_of_the_daemon_leaves_a_running_terminal_interrupted_once_with_its_persisted_screen` | state recovery |
| Graceful restart with a running terminal | `crates/noetaxis-daemon/tests/terminals_recovery.rs` | `a_graceful_stop_leaves_a_running_terminal_interrupted_once_with_its_final_screen` | state recovery |
| A terminal stays served while its input waits | `crates/noetaxis-daemon/tests/terminals_recovery.rs` | `a_terminal_whose_input_waits_still_resizes_snapshots_and_takes_a_kill` | continuation of running work |
| Graceful restart while a terminal's input waits | `crates/noetaxis-daemon/tests/terminals_recovery.rs` | `a_graceful_stop_while_a_terminals_input_waits_records_daemon_shutdown` | state recovery |
| No zombie or leaked descriptor after a process exit | `crates/noetaxis-daemon/tests/terminals_recovery.rs` | `a_reaped_terminal_leaves_no_zombie_and_no_descriptor` | continuation of running work |
| No zombie or leaked descriptor after a graceful stop | `crates/noetaxis-daemon/tests/terminals_recovery.rs` | `a_graceful_stop_with_a_running_terminal_leaves_no_zombie_and_no_descriptor` | state recovery |
| No zombie or leaked descriptor after `kill -9` and a restart | `crates/noetaxis-daemon/tests/terminals_recovery.rs` | `kill_9_and_a_restart_leave_no_zombie_and_no_descriptor` | state recovery |
| Remote input grant | `crates/noetaxis-daemon/tests/terminals_remote.rs` | `terminal_input_from_a_device_follows_its_grant` | continuation of running work |
| Environment allowlist | `crates/noetaxis-daemon/tests/terminals_remote.rs` | `a_terminals_environment_holds_only_the_named_variables_and_no_secret` | continuation of running work |

The CLI's companion is `crates/noetaxis-cli/tests/daemon_terminal.rs`, whose `a_snapshot_prints_the_full_screen_a_program_drew_after_its_attached_client_ended` prints with `noetaxis daemon terminal snapshot`, as a local client and as an enrolled device, the screen a full-screen program drew after the client attached to it ended.
`cargo test -p noetaxis-daemon --test terminals --test terminals_remote --test terminals_recovery` runs the terminal cases alone.
The secret marker test of terminal blocks, `the_passwords_the_device_secret_and_the_local_token_reach_no_terminal_surface` in `crates/noetaxis-daemon/tests/terminal_marker.rs`, drives a full-screen terminal from an enrolled device, follows it from the device and the local owner, restarts the daemon, and scans every surface of the terminal for a source password, the device's secret and the local token; it is no case of section 9, and [docs/security/threat-model.md](security/threat-model.md), "The surfaces of Phase 5, and the test that scans each", maps it.

## Agent blocks

The Agent blocks Phase 5 delivered ([ADR 0041](decisions/0041-claude-code-adapter.md)) add the cases below, with the same two labels and under the same rules: each test starts its own `noetaxisd`, whose Claude Code is the fake executable of `crates/noetaxis-daemon/examples/fake_claude.rs`, drives Agent blocks over the protocol on the local listener or, for an enrolled device, on the TLS remote listener, and waits on events, responses, recorded starts of the fake and exits, never on a fixed sleep.
The tests of `crates/noetaxis-cli/tests/` also launch the real `noetaxis mcp` that the block's run-local MCP configuration names, as Claude Code does, so a permission request or a query travels through that server.
The two recovery tests name their case after `Cross-device case:` and their label after `Section 9 label:` in their documentation comment.

| Case | Test file | Test function | Label |
| --- | --- | --- | --- |
| Replay of the transcript captured from Claude Code | `crates/noetaxis-daemon/tests/agent_replay.rs` | `a_replayed_capture_reaches_the_event_stream_and_the_block_state` | state recovery |
| Permission approved from a second client | `crates/noetaxis-cli/tests/daemon_agent_permissions.rs` | `a_permission_request_through_the_blocks_mcp_server_is_approved_by_a_second_client` | continuation of running work |
| Permission denied by timeout | `crates/noetaxis-cli/tests/daemon_agent_permissions.rs` | `a_permission_request_nobody_answers_is_denied_by_the_approval_timeout` | continuation of running work |
| Allowed tool is not prompted | `crates/noetaxis-cli/tests/daemon_agent_permissions.rs` | `an_allowed_tool_is_not_prompted_while_a_tool_off_the_list_needs_an_approval` | continuation of running work |
| Remote device message resumes the session | `crates/noetaxis-daemon/tests/agents.rs` | `a_message_from_an_enrolled_device_resumes_the_session_as_that_device` | continuation of running work |
| A later client finds the block, and a running turn takes no message | `crates/noetaxis-daemon/tests/agents.rs` | `a_late_client_finds_the_block_and_a_running_turn_takes_no_message` | state recovery |
| Restart leaves the block interrupted | `crates/noetaxis-daemon/tests/agents_recovery.rs` | `kill_9_and_a_restart_leave_a_running_agent_block_interrupted_once_with_its_transcript` | state recovery |
| Graceful stop | `crates/noetaxis-daemon/tests/agents_recovery.rs` | `a_graceful_stop_interrupts_a_running_agent_block_and_leaves_no_claude_code_process` | state recovery |
| Argument list | `crates/noetaxis-daemon/tests/agents.rs` | `the_fake_receives_the_documented_arguments_for_a_first_and_a_resumed_run` | continuation of running work |
| Configuration isolation | `crates/noetaxis-daemon/tests/agents.rs` | `the_daemon_reads_and_writes_nothing_of_claude_codes_own_configuration` | continuation of running work |
| Bounds | `crates/noetaxis-daemon/tests/agents.rs` | `oversize_texts_and_unreadable_lines_are_bounded_and_flagged_without_a_crash` | state recovery |
| Provenance | `crates/noetaxis-cli/tests/daemon_agent_permissions.rs` | `an_artifact_of_a_query_through_the_blocks_mcp_server_names_the_block_and_others_none` | state recovery |
| Marker | `crates/noetaxis-cli/tests/daemon_agent_marker.rs` | `the_marker_reaches_no_agent_block_surface_at_the_default_log_level` and `the_marker_reaches_no_agent_block_surface_at_the_most_verbose_log_level` | state recovery |

The CLI's companion is `crates/noetaxis-cli/tests/daemon_agent.rs`, whose `agent_blocks_are_created_messaged_resumed_shown_and_followed_as_an_enrolled_device` drives a block with `noetaxis daemon agent` as an enrolled device over TLS, and `agent_blocks_are_created_messaged_resumed_shown_and_followed_as_a_local_client` as a local client.
`cargo build -p noetaxis-daemon --example fake_claude && cargo test -p noetaxis-daemon --test agent_replay --test agents --test agents_recovery` runs the daemon's cases alone, the build first since selecting test targets does not build the fake; the CLI's need the sibling `noetaxisd` and the built fake, so build both with `cargo test --workspace --no-run`, which also builds the fake example, and then run `cargo test --workspace --test daemon_agent --test daemon_agent_permissions`, and the marker test with `bash scripts/postgres-fixture.sh run cargo test --workspace --test daemon_agent_marker`.

With the terminal and Agent block cases, the cross-device cases of Phase 5 are complete.
The hand run of its last milestone repeated the device's approval and denial of an Agent block's permissions and the reattachment of a full-screen terminal from the device, with the installed Claude Code 2.1.353 instead of the fake, following [docs/guides/operator.md](guides/operator.md); no automated test runs the real Claude Code.
