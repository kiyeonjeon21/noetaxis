# Threat model of the Phase 4 daemon

This document lists what `noetaxisd` and its clients defend against at the end of the remote access milestone of Phase 4, how, and with which test, and what they leave open.
It covers the eight threats of the list in [the master prompt](../master-prompt.md), section 21, "Threat modeling", that remote access raises: unauthorized device access, stolen device, credential theft, replay, remote command execution, artifact leakage, resource exhaustion and SQL policy bypass.
The other three of that list, compromised agents, malicious database content and untrusted drivers, belong to later milestones and are not covered here.
[ADR 0019](../decisions/0019-local-transport-and-local-authentication.md) records the local transport and its token, [ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md) the remote transport and device authentication, [ADR 0021](../decisions/0021-credentials-and-secret-storage.md) the source credentials, [ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md) the artifacts and [ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md) the execution of queries; [docs/protocol/v1.md](../protocol/v1.md) is the wire contract.

## Scope and assumptions

The system is one `noetaxisd` on one machine, its state directory, the `noetaxisd` administrative commands, and `noetaxis daemon` clients, on the same machine over the local listener or on other machines, as enrolled devices, over the remote listener.

- The operating system user who owns the state directory is trusted, and so is every process running as that user on the daemon's machine: it can read the local token, the TLS key and the store, and act as the daemon's owner.
  Separating processes of one user is out of scope.
- The daemon's machine is not compromised; an attacker with that user's access or root owns the daemon.
- The network between a device and the remote listener is hostile: an attacker can read, drop, change and inject traffic, and can connect to the remote listener from anywhere it is reachable, the loopback address of the daemon's machine included.
- The channel the owner uses to hand an enrollment payload to a device, such as a message to oneself or a copy between one's own terminals, is trusted for the payload's short lifetime.
- An enrolled device is trusted as much as a local client, apart from the device operations; there are no per-device or per-workspace permissions in Phase 4.

## How the tests are cited

Each threat names the tests that cover its mitigations by their function names in backticks, after the file under `crates/` that holds them.
The test `crates/noetaxis-daemon/tests/threat_model.rs` reads this document, takes every backticked lowercase name with at least three underscores as a cited test, and fails unless each is a test function under `crates/` that is not ignored, and unless each of the eight threat sections below cites a test or says "not mitigated in Phase 4".
Names with fewer underscores, such as error codes, are not taken as tests.
The tests run under `cargo test --workspace` and `cargo test -p noetaxis-daemon`; the PostgreSQL ones need the fixture server ([AGENTS.md](../../AGENTS.md), "The PostgreSQL fixture"), and the CLI's remote tests need the built `noetaxisd` beside `noetaxis`, which `cargo test --workspace` provides.

## Unauthorized device access

A party that is not an enrolled device, or not the daemon's owner, tries to use the daemon: over the network on the remote listener, from another user's process on the daemon's machine, or by enrolling itself.

Mitigation in Phase 4:

- The local listener binds a loopback address only, and every request on it carries the owner's local token, a 256-bit random value in an owner-only file, compared in constant time.
  A non-loopback `--listen` is refused before the daemon starts, also beside a remote listener.
- The remote listener exists only with `noetaxisd run --remote-listen`, speaks TLS on every connection, and has no option that turns TLS or the device check off.
  A plain-text request, even with a valid credential, never reaches a route and gets no HTTP answer.
- Every request and WebSocket upgrade on the remote listener but `POST /negotiate` and the enrollment carries `Authorization: Device <device_id>.<secret>`, checked against the store before any route runs, whatever the client's address, loopback included.
  A missing, malformed, unknown or wrong credential is `unauthenticated`, an unknown device ID and a wrong secret alike, and the local token is not accepted there; a device credential is not accepted on the local listener.
- The device secret is 256 random bits, and the store compares the SHA-256 digests of the presented and the stored secret in constant time, against a dummy digest for an unknown ID.
- Enrolling needs an enrollment token that only the owner can issue, with `noetaxisd device token` on the daemon's machine: 256 random bits, single-use, expiring after 10 minutes by default and 24 hours at most.
- An enrolled device can neither list, revoke nor enroll devices nor issue tokens: those operations are on the local listener and the administrative commands only.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade`, `plain_http_with_a_valid_credential_on_the_remote_port_gets_no_http_answer_and_changes_nothing`, `a_non_loopback_local_listen_is_refused_before_start_even_with_a_remote_listener`, `a_used_an_expired_or_an_invalid_token_is_refused_with_its_code_and_enrolls_nothing` and `device_operations_are_split_between_the_listeners`.
- `crates/noetaxis-daemon/tests/store_devices.rs`: `a_wrong_secret_and_an_unknown_or_malformed_id_are_refused_alike` and `an_unknown_malformed_or_wrong_token_is_refused_as_invalid`.
- `crates/noetaxis-daemon/tests/protocol.rs`: `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it` and `run_refuses_a_non_loopback_listen_address_before_it_touches_the_state_directory`.
- Unit tests: `transport::device::tests::only_the_negotiation_and_the_enrollment_pass_without_a_credential`, `device_auth::tests::only_the_stored_hash_matches` and `device_auth::tests::random_hex_is_256_fresh_bits_in_lowercase_hex` in `crates/noetaxis-daemon/src`.

Not mitigated in Phase 4:

- Failed authentication is not rate limited and causes no lockout: a client can try credentials and tokens as fast as the daemon answers.
  Guessing a 256-bit secret or token stays infeasible, but each try costs the daemon a TLS handshake and a store read.
- Any process of the owner's user on the daemon's machine is the owner (ADR 0019).
- There are no per-device or per-workspace permissions: an enrolled device can do everything a local client can, apart from the device operations.

## Stolen device

An enrolled device, or a copy of its credential file, falls into an attacker's hands.

Mitigation in Phase 4:

- The owner revokes the device with `noetaxisd device revoke <DEVICE_ID>` beside the running daemon or with `POST /v1/devices/{device_id}/revoke` on the local listener.
  The device's next request and upgrade are refused with `device_revoked`, since the daemon reads the device from its store on every request, and its open event streams are closed with the close code 4005 and the reason `device_revoked`, at once for a revoke through the protocol and at the daemon's next read of its store, every 250 milliseconds, for the command.
  Neither needs a restart, other devices and local clients go on, and a revocation made while the daemon has no remote listener holds once it has one again.
- A revocation is permanent: a revoked device stays revoked from its first revoke, and connecting again needs a new enrollment, which needs the owner.
- The credential file is created with mode 0600, the client refuses one that other users may read or write, and no output of the client shows the secret.
- A stolen device cannot entrench itself: it cannot enroll another device, issue a token or undo its revocation.
- A stolen device cannot take the daemon's own secrets with it: a source registration from the remote listener with an `env` or `file` credential is refused before the daemon reads anything or connects anywhere ("Credential theft").
  So it cannot have the daemon send it the TLS key, with which it could impersonate the daemon to every other device and which a revocation would not take back, or the local token.

Tests:

- `crates/noetaxis-daemon/tests/remote_revocation.rs`: `a_device_revoked_by_the_administrative_command_loses_its_stream_and_its_requests`, `a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests` and `a_revocation_made_without_a_remote_listener_holds_once_it_is_back`.
- `crates/noetaxis-daemon/tests/store_devices.rs`: `a_revoke_keeps_its_first_time_and_a_revoked_device_is_told_apart_only_with_its_secret`.
- `crates/noetaxis-daemon/tests/devices_admin.rs`: `device_revoke_prints_ok_keeps_the_first_time_and_refuses_an_unknown_device`.
- `crates/noetaxis-cli/tests/daemon_remote.rs`: `a_revoked_device_has_its_follow_ended_and_its_next_command_refused` and `an_enrolled_device_lists_attaches_snapshots_and_follows_as_a_local_client_does`, which also checks the file's mode 0600 and the refusal of a file at 0644.
- `crates/noetaxis-daemon/tests/remote.rs`: `a_device_registering_a_source_with_an_env_or_file_credential_is_refused_without_connecting`.
- Unit test: `service::devices::tests::the_revocation_set_wakes_its_watchers_only_when_it_grows` in `crates/noetaxis-daemon/src`.

Not mitigated in Phase 4:

- Until the owner notices the theft and revokes the device, the thief is the device: device credentials do not expire, and nothing detects their use from an unusual place.
  Until then it can also read the daemon's store by registering it as a source, as "Credential theft" describes.
- The secret is protected on the device by the file's mode alone, not by an operating system keychain or a hardware-bound key, so a copy of the file works from any machine.
- A request that passed the device check before the revocation committed completes.

## Credential theft

An attacker obtains a device secret, an enrollment token, the local token or the TLS key: on the network, from the daemon's store, logs, backups or exports, or from a client's output.

Mitigation in Phase 4:

- The store keeps only the SHA-256 digest of each enrollment token and device secret, in 32-byte columns; the raw values are in no store file, WAL, log line at any level, event, response other than the one enrollment answer, error, backup or export.
  The token and secret types have no `Display` and a redacting `Debug`, and so do the protocol's request and response bodies that carry them.
- Every remote connection is TLS, and the client trusts the daemon's certificate only by the SHA-256 fingerprint the enrollment payload carries, all 32 bytes compared in constant time, with no fallback to the web PKI or to plain text.
  A server with another certificate fails the handshake before the client sends a request, a token or a credential, so a party in the middle learns none of them, and an enrollment against the wrong server does not use up its token.
- The TLS key is an owner-only file (0600) of the state directory, never in a backup or an export, and no error or debug output shows it.
- The local token is never accepted on the remote listener, so it never needs to leave the daemon's machine, and it is in no output, response, backup or export.
- An enrolled device cannot make the daemon read a secret of the daemon's machine for it.
  An `env` or `file` credential makes the daemon read one of its own environment variables or files and send the value as the PostgreSQL password, in clear when the server asks for it so; from a device, that would let it name a server it controls and receive the TLS key, the local token or any variable of the daemon's environment.
  So a source registration from the remote listener with such a credential is refused with `invalid_request` before the idempotency key is looked up, before anything is read and before any connection is attempted.
  Whether a request comes from a device is decided by the listener that accepted its connection, not by anything in the request.
  A device gives a source password itself, with a `password` credential or in the URL; a local client may still name the daemon's environment and files.

Tests:

- `crates/noetaxis-daemon/tests/remote_secrets.rs`: `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers`, which searches the store, its WAL, every other file of the state directory, the log at `trace`, the events on both listeners, a backup, an export and the refusals.
- `crates/noetaxis-daemon/tests/store_devices.rs`: `the_database_and_its_wal_hold_no_raw_token_or_secret` and `the_devices_table_keeps_32_byte_digests_and_revocations`; `crates/noetaxis-daemon/tests/store_migrations.rs`: `the_devices_table_keeps_a_secret_hash_and_never_the_secret`.
- `crates/noetaxis-cli/tests/daemon_remote.rs`: `a_server_with_another_certificate_sees_no_completed_handshake_and_no_request`, `a_credential_file_with_another_fingerprint_fails_before_any_request` and `enrollment_refuses_an_existing_file_a_used_or_expired_payload_and_another_certificate`.
- `crates/noetaxis-daemon/tests/remote.rs`: `the_fingerprint_and_a_device_credential_survive_a_restart_with_the_key_owner_only` and `a_device_registering_a_source_with_an_env_or_file_credential_is_refused_without_connecting`, whose test server receives no connection for an `env` credential naming a variable of the daemon or a `file` credential naming its TLS key or its local token; `crates/noetaxis-daemon/tests/devices_admin.rs`: `the_identity_debug_form_shows_the_fingerprint_and_never_the_key` and `an_invalid_key_file_is_refused_without_quoting_it`.
- `crates/noetaxis-daemon/tests/protocol.rs`: `the_local_token_appears_in_no_output_and_no_response_body`; `crates/noetaxis-daemon/tests/logging.rs`: `the_most_verbose_level_writes_json_records_without_the_token`.
- Unit tests: `daemon_remote::tests::the_verifier_accepts_exactly_the_certificate_with_the_pinned_fingerprint` and `daemon_remote::tests::an_invalid_credential_file_is_refused_without_quoting_the_secret` in `crates/noetaxis-cli/src`; `device_auth::tests::a_token_names_its_id_and_hides_its_text` and `device_auth::tests::a_device_secret_hides_its_text` in `crates/noetaxis-daemon/src`; `message::tests::debug_never_shows_an_enrollment_token_or_a_device_secret` and `remote::tests::enrollment_payload_debug_never_shows_the_token` in `crates/noetaxis-protocol/src`.

Not mitigated in Phase 4:

- The enrollment payload carries its token in clear: whoever reads the payload before the device uses it can enroll in its place, within the token's lifetime.
  The owner sees such a device in `noetaxisd device list` and can revoke it, and the real device's enrollment is then refused with `enrollment_token_used`.
- The digests in a store copy, a backup or an export allow an offline check of a guessed secret; with 256-bit random secrets this is infeasible, which is why the digest has no salt and no slow hash (ADR 0025).
- The TLS key and the credential files are protected by file modes alone; the operating system user who owns them is trusted.
- An enrolled device can still read files of the state directory by registering them as sources, within what a source kind opens.
  The store, `store.sqlite3`, opens as a `sqlite` source, and so does each graph file under `graphs/`.
  Through the store a device reads every workspace, session and event, every query's statement and error, the artifacts' metadata, the responses kept for idempotency keys, each source's location without its password and its credential reference (a variable name, a file path or a stored item's ID, never the password), and each device's ID, name and times with the SHA-256 digests of the device secrets and enrollment tokens.
  The digests do not authenticate, since the daemon hashes what a client presents, and a 256-bit random value cannot feasibly be found from its digest (see the item on digests above).
  The TLS key (`tls-key.pem`), the certificate, the local token (`local-token`), the address files and the file backend's secret items under `secrets/` do not open as any source: none is a SQLite or DuckDB database, and none has the `.csv`, `.parquet` or `.json` extension a file source needs, and DuckDB's containment refuses a statement that reads another file.
  Neither does an artifact file, which the device reads through the protocol anyway.

## Replay

An attacker records traffic or requests and sends them again: a TLS record, a whole request, an enrollment, or a mutating request.

Mitigation in Phase 4:

- TLS through rustls protects every record of a connection against replay, reordering and change, and recorded records cannot be played into a new connection.
  The daemon accepts no TLS 1.3 early data, which is the one part of TLS that can be replayed; rustls leaves it off unless a server enables it, and the daemon does not ([technology evaluation](../architecture/technology-evaluation.md), "The remote access milestone").
- An enrollment token is single-use: the transaction that enrolls a device marks the token used, so a second enrollment with it, also one racing the first, is refused with `enrollment_token_used` and creates no device, and an expired token is refused with `enrollment_token_expired`.
- A mutating request carries an idempotency key, so the same request sent again is answered with the first response and performed once, and the same key with another request is refused.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `a_used_an_expired_or_an_invalid_token_is_refused_with_its_code_and_enrolls_nothing` and `two_concurrent_enrollments_with_one_token_enroll_exactly_one_device`.
- `crates/noetaxis-daemon/tests/store_devices.rs`: `a_second_enrollment_with_one_token_is_refused_as_used_and_creates_no_device`, `an_expired_token_is_refused_and_creates_no_device` and `an_enrollment_failed_at_its_last_moment_leaves_no_device_and_an_unused_token`.
- `crates/noetaxis-daemon/tests/protocol.rs`: `a_key_retried_on_a_new_connection_answers_the_first_response_and_changes_once` and `a_key_reused_for_another_request_is_refused_and_changes_nothing`; `crates/noetaxis-daemon/tests/queries.rs`: `retried_keys_answer_the_first_response_and_start_nothing_twice`.

Not mitigated in Phase 4:

- The device credential is a bearer secret, bound neither to the TLS connection nor to a nonce: a party that learned it can present it again on a connection of its own until the device is revoked.
  Binding it, by mutual TLS or a proof of possession, is a non-goal of Phase 4.

## Remote command execution

An attacker, or an enrolled device, makes the daemon run a command, a program or code of its choosing on the daemon's machine.

Mitigation in Phase 4:

- The protocol has no operation that runs a process, a shell or a terminal, loads code or writes a file the client names: a client registers sources, runs SQL blocks read-only, reads and deletes artifacts and follows events, and every other path is `not_found`.
- The only statements a client sends are SQL, run read-only within the limits of "SQL policy bypass" below; DuckDB runs contained, with external access, extension installs and loads and setting changes refused, so a statement can neither read another file nor write one.
- The administrative commands, which change devices and the store directly, run only on the daemon's machine with access to the state directory; an enrolled device cannot reach them or the device operations.
- The daemon is written in Rust without `unsafe` code of its own, and parses every request body as a typed JSON message.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `device_operations_are_split_between_the_listeners` and `every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade`.
- `crates/noetaxis-daemon/tests/queries.rs`: `write_statements_end_failed_read_only_and_change_neither_the_source_nor_the_artifacts` and `the_new_routes_refuse_bad_requests_and_clients_without_the_local_token`.
- `crates/noetaxis-core/tests/sqlite_query.rs`: `statements_that_change_files_or_the_connection_are_refused`; `crates/noetaxis-core/tests/duckdb_containment.rs`: `containment_other_file_is_not_readable` and `containment_attach_is_refused`; unit test `duckdb::tests::engine_refuses_copy_and_export` in `crates/noetaxis-core/src`.

Not mitigated in Phase 4:

- A PostgreSQL source runs as the role its registration names, and what that role may do beyond writing, such as calling a function with effects outside the database, is limited by the role's privileges and the server's read-only transaction, not by the daemon.
- An enrolled device can register as a source any database file, or file or directory of a source kind's extension, that the daemon's user can read, the daemon's own store included ("Credential theft"), and any PostgreSQL server the daemon's machine can reach, and query it; there is no allowlist of locations.

## Artifact leakage

The results of queries, kept as artifact files, or their metadata, reach someone who should not have them: on the network, from the state directory, through events, or through a backup or export.

Mitigation in Phase 4:

- Artifacts are read only through an authenticated listener: with the local token, or over TLS with an unrevoked device's credential; a revoked device reads nothing more.
- Artifact files are owner-only (0600) in an owner-only directory (0700), and a deleted artifact's file is removed and its metadata and pages answer `unknown_artifact`.
- Artifacts hold result rows only; their metadata, the query records and the events hold no credential, and events hold no result row or statement.
- An export holds the store copy and the recorded artifact files only, never a secret item, the local token, the TLS key or a listen address.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade`; `crates/noetaxis-daemon/tests/remote_revocation.rs`: `a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests`.
- `crates/noetaxis-daemon/tests/artifacts.rs`: `a_delete_removes_the_file_and_makes_the_metadata_and_the_pages_unknown`; `crates/noetaxis-daemon/tests/process.rs`: `state_files_are_owner_only_under_a_permissive_umask`.
- `crates/noetaxis-daemon/tests/queries.rs`: `the_events_of_a_query_on_the_stream_equal_their_replay_and_hold_no_rows`; `crates/noetaxis-daemon/tests/queries_postgres.rs`: `the_marker_password_is_in_no_query_record_artifact_event_error_or_log` and `an_export_holds_no_marker_password_no_local_token_and_no_secret_item`.
- `crates/noetaxis-daemon/tests/remote_secrets.rs`: `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers`, for the backup and the export.

Not mitigated in Phase 4:

- Every enrolled device can read every workspace's artifacts; there are no per-workspace access lists.
- Artifact files are not encrypted at rest; their protection is the state directory's file modes.
- What a client does with the rows it read, such as printing them, is outside the daemon.

## Resource exhaustion

An attacker, or a careless client, exhausts the daemon's connections, threads, memory, disk or the sources it reads.

Mitigation in Phase 4:

- Each remote connection runs its TLS handshake in a task of its own with a 10-second timeout, so stalled or slow handshakes hold back no other client and are dropped.
- A client that does not read its event stream is closed as `slow_consumer` once its bounded buffer fills with live events, and the other streams go on.
- Queries run within a per-daemon and a per-source concurrency limit, the block's row limit and statement timeout, and the artifact caps, and a workspace's artifacts within its quota.
- The store keeps a bounded number of events per workspace, and a client message on the event stream is bounded in size.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `stalled_connections_that_never_start_tls_hold_back_no_other_client`.
- `crates/noetaxis-daemon/tests/events.rs`: `a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up`.
- `crates/noetaxis-daemon/tests/execution.rs`: `the_daemon_limit_queues_an_execution_until_a_slot_frees` and `the_source_limit_queues_only_executions_on_the_busy_source`; `crates/noetaxis-daemon/tests/queries.rs`: `a_result_past_the_row_limit_ends_failed_with_row_limit_and_keeps_nothing` and `a_statement_past_its_timeout_ends_failed_with_statement_timeout_not_cancelled`.
- `crates/noetaxis-daemon/tests/artifacts.rs`: `a_low_row_cap_and_a_low_byte_cap_truncate_within_the_cap_and_a_small_result_is_whole` and `a_low_quota_fails_with_quota_exceeded_and_keeps_nothing_until_an_artifact_is_deleted`.
- `crates/noetaxis-daemon/tests/store.rs`: `retention_keeps_the_last_events_and_answers_an_older_cursor_as_too_old`.

Not mitigated in Phase 4:

- Failed authentication attempts are not rate limited, and the number of connections, TLS handshakes and requests per client is not limited.
- There are no per-device quotas: one enrolled device can fill a workspace's artifact quota or hold the query slots for the others.
- The number of enrolled devices and of issued enrollment tokens has no bound; only the owner can create them.

## SQL policy bypass

A client gets a statement past the read-only policy: a write, several statements, a change of the session's settings, or a read of a file or server the source does not name.

Mitigation in Phase 4:

- Each connector checks every statement before it runs it: SQLite prepares it and refuses anything that is not read-only or that touches files or the connection, DuckDB accepts a single `SELECT` only and runs contained, and PostgreSQL's client-side check refuses writes, `SET`, `COPY ... FROM` and several statements and runs the rest in a read-only transaction, which refuses a write the check let through.
- A statement the check refuses never runs: its query goes from `queued` straight to `failed` with `read_only`, without `running`, and the source is unchanged.
- A setting changed by a function does not outlive its query on PostgreSQL.

Tests:

- `crates/noetaxis-daemon/tests/queries.rs`: `write_statements_end_failed_read_only_and_change_neither_the_source_nor_the_artifacts` and `a_query_refused_before_its_statement_runs_goes_from_queued_to_failed_without_running`.
- `crates/noetaxis-daemon/tests/queries_postgres.rs`: `a_write_refused_by_the_client_check_never_runs_and_a_write_the_server_refuses_ran`.
- `crates/noetaxis-core/tests/sqlite_query.rs`: `write_statements_are_refused_as_read_only`, `statements_that_change_files_or_the_connection_are_refused` and `check_statement_refuses_what_execute_refuses_and_runs_nothing`.
- `crates/noetaxis-core/tests/duckdb.rs`: `non_select_and_multi_statement_sql_is_refused_before_it_runs`; `crates/noetaxis-core/tests/duckdb_containment.rs`: `containment_other_file_is_not_readable` and `containment_attach_is_refused`.
- `crates/noetaxis-core/tests/postgres_readonly.rs`: `every_forbidden_action_is_refused_before_execution`, `the_read_only_transaction_refuses_a_write_the_client_check_accepts`, `check_statement_refuses_what_the_client_check_refuses_and_sends_nothing` and `a_session_setting_changed_by_a_function_does_not_outlive_the_query`.

Not mitigated in Phase 4:

- Reads are not restricted: a statement reads every table and view the source's file or role allows.
- On PostgreSQL, effects outside the database that a function may have are limited by the role's privileges, not by the daemon (see "Remote command execution").
