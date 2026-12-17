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
