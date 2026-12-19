# Threat model

This document lists what `noetaxisd`, its clients and its MCP server `noetaxis mcp` defend against at the end of Phase 5, how, and with which test, and what they leave open.
Phase 4 built the daemon and its remote access; Phase 5 added the MCP server, agent queries under a query policy, approvals and correction proposals, terminal blocks and Agent blocks that run Claude Code ([ROADMAP.md](../../ROADMAP.md), "Phase 5 - Agent and terminal integration").
The first eight sections are the threats of the list in [the master prompt](../master-prompt.md), section 21, "Threat modeling", that remote access raises: unauthorized device access, stolen device, credential theft, replay, remote command execution, artifact leakage, resource exhaustion and SQL policy bypass.
Each states what Phase 4 built against it, and what Phase 5 added where Phase 5 changed it.
"Remote command execution" counts the two Phase 5 features that run a process on the daemon's machine: terminal blocks, whose creation runs the command a client names ([ADR 0040](../decisions/0040-persistent-terminal-blocks.md)), and Agent blocks, whose operations start Claude Code ([ADR 0041](../decisions/0041-claude-code-adapter.md)).
Two more threats of that list, compromised agents and malicious database content, are the subject of the sections after them: "Prompt injection" and "Data exfiltration through agent tools" state them across every agent and every channel, and "Agent queries and prompt injection", "Approvals and correction proposals", "Agent execution", "Prompt injection through tool results" and "Device messages as execution reach" give the detail of each Phase 5 feature.
The last of that list, untrusted drivers, is not covered here.
A section states what is left open under "Not mitigated in Phase 4" when Phase 4 left it open, and under "Residual risks not mitigated in Phase 5" for what Phase 5 added or left open; what a Phase 4 list names is still open at the end of Phase 5 unless its own text says what Phase 5 changed.
[ADR 0019](../decisions/0019-local-transport-and-local-authentication.md) records the local transport and its token, [ADR 0025](../decisions/0025-remote-transport-and-device-authentication.md) the remote transport and device authentication, [ADR 0021](../decisions/0021-credentials-and-secret-storage.md) the source credentials, [ADR 0023](../decisions/0023-artifact-storage-and-portable-export.md) the artifacts and [ADR 0024](../decisions/0024-execution-states-recovery-and-shutdown.md) the execution of queries; [docs/protocol/v1.md](../protocol/v1.md) is the wire contract.
[ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md) records where the MCP server runs and how it reaches the daemon, [ADR 0033](../decisions/0033-mcp-read-tools-and-output-bounds.md) the bounds of its output, and the sections below name the other decisions of Phase 5 where they apply.

## Scope and assumptions

The system is one `noetaxisd` on one machine, its state directory, the `noetaxisd` administrative commands, and `noetaxis daemon` clients, on the same machine over the local listener or on other machines, as enrolled devices, over the remote listener.
Since Phase 5 it also holds `noetaxis mcp`, which an agent starts over stdio and which reaches the daemon as one of those clients, with the local token or a device's credential, and the processes the daemon starts: a terminal block's program and an Agent block's Claude Code.

- The operating system user who owns the state directory is trusted, and so is every process running as that user on the daemon's machine: it can read the local token, the TLS key and the store, and act as the daemon's owner.
  Separating processes of one user is out of scope.
- The daemon's machine is not compromised; an attacker with that user's access or root owns the daemon.
- The network between a device and the remote listener is hostile: an attacker can read, drop, change and inject traffic, and can connect to the remote listener from anywhere it is reachable, the loopback address of the daemon's machine included.
- The channel the owner uses to hand an enrollment payload to a device, such as a message to oneself or a copy between one's own terminals, is trusted for the payload's short lifetime.
- An enrolled device is trusted as much as a local client, apart from the device operations; there are no per-device or per-workspace permissions in Phase 4.
  Since the terminal block milestone of Phase 5, one per-device permission exists: a device drives a terminal, creating one, sending input, resizing or signalling it, only while it holds the terminal input grant ("Remote command execution").
  Driving an Agent block needs no such grant: every enrolled device that is not revoked may create one, send it messages, resume it and decide its approvals ("Device messages as execution reach").
- An agent and everything it reads are not trusted: an agent connected over MCP, an Agent block's Claude Code or an agent in a terminal block may act against the owner by its own choice or because text it read told it to ("Prompt injection").
  The daemon bounds what such an agent does through the MCP tools and through an Agent block; an agent runtime that runs as the owner's user and reads the local token is the owner to the daemon, by the first assumption above.

## How the tests are cited

Each threat names the tests that cover its mitigations by their function names in backticks, after the file under `crates/` that holds them.
The test `crates/noetaxis-daemon/tests/threat_model.rs` reads this document, takes every backticked lowercase name with at least three underscores as a cited test, and fails unless each is a test function under `crates/` that is not ignored, unless each of the eight threat sections below, and each of the three Agent block sections at the end, cites a test or says "not mitigated in Phase 4" or "not mitigated in Phase 5", and unless each of "Remote command execution", "Prompt injection" and "Data exfiltration through agent tools" cites a test and says "not mitigated in Phase 5".
Names with fewer underscores, such as error codes, are not taken as tests.
The tests run under `cargo test --workspace` and `cargo test -p noetaxis-daemon`; the PostgreSQL ones need the fixture server ([AGENTS.md](../../AGENTS.md), "The PostgreSQL fixture"), and the CLI's remote tests need the built `noetaxisd` beside `noetaxis`, which `cargo test --workspace` provides.
The Agent block tests run the fake Claude Code `fake_claude` (`crates/noetaxis-daemon/examples/fake_claude.rs`), which `cargo test` builds, in place of the real one.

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

So no listener accepts a client from a non-loopback address without authenticating it: the local listener cannot be bound to one, and the remote listener authenticates every request and upgrade from any address, but the version negotiation and the enrollment, which needs a token only the owner issues.
Phase 5 adds no listener: `noetaxis mcp` speaks MCP over its standard input and output and reaches the daemon as a client of one of the two listeners ([ADR 0031](../decisions/0031-mcp-server-placement-and-transport.md)), an Agent block's Claude Code starts its own `noetaxis mcp` the same way, and the output stream of a terminal is a WebSocket route of the two listeners under the same authentication.
`run_refuses_a_non_loopback_listen_address_before_it_touches_the_state_directory`, `a_non_loopback_local_listen_is_refused_before_start_even_with_a_remote_listener` and `every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade` below test the three parts of this.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade`, `plain_http_with_a_valid_credential_on_the_remote_port_gets_no_http_answer_and_changes_nothing`, `a_non_loopback_local_listen_is_refused_before_start_even_with_a_remote_listener`, `a_used_an_expired_or_an_invalid_token_is_refused_with_its_code_and_enrolls_nothing` and `device_operations_are_split_between_the_listeners`.
- `crates/noetaxis-daemon/tests/store_devices.rs`: `a_wrong_secret_and_an_unknown_or_malformed_id_are_refused_alike` and `an_unknown_malformed_or_wrong_token_is_refused_as_invalid`.
- `crates/noetaxis-daemon/tests/protocol.rs`: `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it` and `run_refuses_a_non_loopback_listen_address_before_it_touches_the_state_directory`.
- Unit tests: `transport::device::tests::only_the_negotiation_and_the_enrollment_pass_without_a_credential`, `device_auth::tests::only_the_stored_hash_matches` and `device_auth::tests::random_hex_is_256_fresh_bits_in_lowercase_hex` in `crates/noetaxis-daemon/src`.

Not mitigated in Phase 4:

- Failed authentication is not rate limited and causes no lockout: a client can try credentials and tokens as fast as the daemon answers.
  Guessing a 256-bit secret or token stays infeasible, but each try costs the daemon a TLS handshake and a store read.
- Any process of the owner's user on the daemon's machine is the owner (ADR 0019).
- There are no per-workspace permissions, and the one per-device permission is the terminal input grant of Phase 5: an enrolled device can do everything a local client can, apart from the device operations and, without the grant, driving a terminal.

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
  Until then it can read every workspace, artifact and source the daemon serves, though not the daemon's state directory through a source ("Credential theft").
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
- No source can read the daemon's state directory, whoever registers or opens it, a local client or an enrolled device.
  Each path a source would read, its location and each data file of a `csv`, `parquet` or `json` directory, is canonicalized and compared component by component with the canonicalized state directory (`service::sources::resolves_into`), so a symbolic link or a `..` segment counts by where it leads, and a sibling such as `state-other` is outside.
  A state directory that cannot be canonicalized counts every existing path as inside, so the check fails closed.
  A registration whose location or one of whose data files resolves into the state directory, the state directory itself or one of its subdirectories as a directory source included, is refused with `invalid_request` before the idempotency key is looked up and before anything is opened or stored, and the refusal names neither the location nor anything of the directory's files.
  The same check runs again each time a registered source opens, on the shared path that builds its connector configurations (`Target::configs`), for discovery and for a query, so a source whose link was retargeted into the state directory after its registration is refused with `source_unavailable`: discovery records nothing, and its query ends `failed` from `queued` with no artifact.
  So no client reads the store, the graph files, the artifact files, the file backend's secret items, the TLS key or the local token through a source.

Tests:

- `crates/noetaxis-daemon/tests/remote_secrets.rs`: `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers`, which searches the store, its WAL, every other file of the state directory, the log at `trace`, the events on both listeners, a backup, an export and the refusals.
- `crates/noetaxis-daemon/tests/store_devices.rs`: `the_database_and_its_wal_hold_no_raw_token_or_secret` and `the_devices_table_keeps_32_byte_digests_and_revocations`; `crates/noetaxis-daemon/tests/store_migrations.rs`: `the_devices_table_keeps_a_secret_hash_and_never_the_secret`.
- `crates/noetaxis-cli/tests/daemon_remote.rs`: `a_server_with_another_certificate_sees_no_completed_handshake_and_no_request`, `a_credential_file_with_another_fingerprint_fails_before_any_request` and `enrollment_refuses_an_existing_file_a_used_or_expired_payload_and_another_certificate`.
- `crates/noetaxis-daemon/tests/remote.rs`: `the_fingerprint_and_a_device_credential_survive_a_restart_with_the_key_owner_only` and `a_device_registering_a_source_with_an_env_or_file_credential_is_refused_without_connecting`, whose test server receives no connection for an `env` credential naming a variable of the daemon or a `file` credential naming its TLS key or its local token; `crates/noetaxis-daemon/tests/devices_admin.rs`: `the_identity_debug_form_shows_the_fingerprint_and_never_the_key` and `an_invalid_key_file_is_refused_without_quoting_it`.
- `crates/noetaxis-daemon/tests/protocol.rs`: `the_local_token_appears_in_no_output_and_no_response_body`; `crates/noetaxis-daemon/tests/logging.rs`: `the_most_verbose_level_writes_json_records_without_the_token`.
- `crates/noetaxis-daemon/tests/remote.rs`: `a_local_client_cannot_register_a_source_that_resolves_into_the_state_directory` and `an_enrolled_device_cannot_register_a_source_that_resolves_into_the_state_directory`, which register, against a real `noetaxisd`, the store file, the store through a link outside the state directory, a `..` path into it, the state directory and its graph directory as `csv` directories, and a directory outside holding a `.csv` link into it, and find each refused with `invalid_request` without the location or any content of the state directory in the answer, with no source and no event recorded.
- `crates/noetaxis-daemon/tests/queries.rs`: `a_source_retargeted_into_the_state_directory_is_refused_by_discovery_and_its_query_fails`, which retargets the links of an SQLite source, a `csv` directory source and a data file of another `csv` directory into the state directory after registration, and finds discovery refused with `source_unavailable` recording nothing and each query `failed` from `queued` with no artifact.
- Unit tests: `daemon_remote::tests::the_verifier_accepts_exactly_the_certificate_with_the_pinned_fingerprint` and `daemon_remote::tests::an_invalid_credential_file_is_refused_without_quoting_the_secret` in `crates/noetaxis-cli/src`; `device_auth::tests::a_token_names_its_id_and_hides_its_text`, `device_auth::tests::a_device_secret_hides_its_text`, `service::sources::tests::the_state_directory_and_every_path_under_it_resolve_into_it`, `service::sources::tests::a_path_outside_a_sibling_with_a_common_prefix_and_a_missing_path_do_not_resolve_into_it` and `service::sources::tests::a_directory_source_reaches_the_state_directory_through_a_data_file_link` in `crates/noetaxis-daemon/src`; `message::tests::debug_never_shows_an_enrollment_token_or_a_device_secret` and `remote::tests::enrollment_payload_debug_never_shows_the_token` in `crates/noetaxis-protocol/src`.

Not mitigated in Phase 4:

- The enrollment payload carries its token in clear: whoever reads the payload before the device uses it can enroll in its place, within the token's lifetime.
  The owner sees such a device in `noetaxisd device list` and can revoke it, and the real device's enrollment is then refused with `enrollment_token_used`.
- The digests in a store copy, a backup or an export allow an offline check of a guessed secret; with 256-bit random secrets this is infeasible, which is why the digest has no salt and no slow hash (ADR 0025).
- The TLS key and the credential files are protected by file modes alone; the operating system user who owns them is trusted.
- The state directory check and the opening of the files are two steps: the check runs when a source is registered and each time its configurations are built, and the engine opens the files afterwards, for a query on its execution thread.
  A local process that retargets a symbolic link, or replaces a directory, on the source's path between the check and the open can make that one opening read the state directory; the next opening is checked again.
  Only a process on the daemon's machine that can change an entry on that path can do this, and the scope trusts every process of the owner's user ("Scope and assumptions"); an enrolled device has no operation that writes a file or a link.
  A source whose path passes through a directory another local user can write gives that user the same window, so a source belongs at a path only the owner can change.
- Only the daemon's own state directory is contained: a source may still name any other file or directory of a source kind that the daemon's user can read, such as another database in the owner's home directory, as "Remote command execution" says.

### The surfaces of Phase 5, and the test that scans each

Phase 5 added three surfaces that could carry a secret, the output of `noetaxis mcp`, the transcripts of Agent blocks and the snapshots and screen files of terminal blocks, beside the events, logs, artifacts, exports and protocol messages of Phase 4.

Mitigation in Phase 5:

- `noetaxis mcp` reads the local token from the state directory, or a device's credential file, to reach the daemon, and no tool result or line of its output holds either, or a source password.
- The environment of a terminal's program and of an Agent block's Claude Code is an allowlist that holds neither the local token, a device credential nor a source password, and the MCP configuration the daemon writes for a turn holds no secret ("Remote command execution", "Agent execution").

Each surface is scanned by the tests of its row for the secrets of its last column: the password of a registered source, a device's secret and the local token.
Each scan is first shown to find a value planted where it looks, so a scan that finds nothing is not vacuous.

| Surface | Tests | Scanned for |
| --- | --- | --- |
| MCP output: every tool result, and the server's stdout and stderr | `crates/noetaxis-cli/tests/daemon_mcp_marker.rs`: `the_marker_reaches_no_mcp_surface_at_the_default_log_level` and `the_marker_reaches_no_mcp_surface_at_the_most_verbose_log_level` | a source password given by reference and one stored, and the local token |
| MCP output of a server on an enrolled device | `crates/noetaxis-cli/tests/daemon_mcp_remote.rs`: `an_enrolled_device_answers_every_read_tool_as_a_local_client_over_the_remote_listener` and `an_enrolled_device_executes_and_inspects_queries_attributed_to_its_device_id` | the device's secret, its enrollment token and the local token |
| Agent block transcripts, with the block, its approval, its events and the arguments, environment and MCP configuration the fake Claude Code received | `crates/noetaxis-cli/tests/daemon_agent_marker.rs`: `the_marker_reaches_no_agent_block_surface_at_the_default_log_level` and `the_marker_reaches_no_agent_block_surface_at_the_most_verbose_log_level` | a source password given by reference and one stored, and the local token |
| Terminal snapshots and the screen files the daemon stores | `crates/noetaxis-daemon/tests/terminals_remote.rs`: `a_terminals_environment_holds_only_the_named_variables_and_no_secret`; `crates/noetaxis-daemon/tests/terminal_marker.rs`: `the_passwords_the_device_secret_and_the_local_token_reach_no_terminal_surface` | the first: a source password the daemon reads from its environment, in the environment the process printed and in every file of the state directory, and the local token; the second: that password, a stored one, the device's secret and the local token, in the snapshot messages of both listeners and of a restarted daemon, read back as text, and in the screen file, as bytes and decoded |
| Events | `crates/noetaxis-daemon/tests/sources_postgres.rs`: `the_marker_reaches_no_surface_at_the_default_log_level` and `the_marker_reaches_no_surface_at_the_most_verbose_log_level`; `crates/noetaxis-daemon/tests/queries_postgres.rs`: `the_marker_password_is_in_no_query_record_artifact_event_error_or_log`; `crates/noetaxis-daemon/tests/remote_secrets.rs`: `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers`; `the_passwords_the_device_secret_and_the_local_token_reach_no_terminal_surface` | a source password, in the store with the payloads; the device's secret and its enrollment token, on both listeners; all three for the events of terminals, in the store and on both listeners |
| Logs | `the_marker_reaches_no_surface_at_the_most_verbose_log_level`; `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers`; `crates/noetaxis-daemon/tests/logging.rs`: `the_most_verbose_level_writes_json_records_without_the_token` | a source password, the device's secret and the local token, each at the most verbose level |
| Artifacts | `the_marker_password_is_in_no_query_record_artifact_event_error_or_log`; `the_marker_reaches_no_mcp_surface_at_the_most_verbose_log_level`; `an_enrolled_device_executes_and_inspects_queries_attributed_to_its_device_id` | a source password, in the metadata, the pages and the files; the device's secret and the local token, in the pages `inspect_artifact` answered |
| Exports | `crates/noetaxis-daemon/tests/queries_postgres.rs`: `an_export_holds_no_marker_password_no_local_token_and_no_secret_item`; `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers` | a source password, the local token and the secret backend's items; the device's secret and its enrollment token, in a backup too |
| Protocol messages | `the_marker_reaches_no_surface_at_the_default_log_level` and `the_marker_reaches_no_surface_at_the_most_verbose_log_level`; `crates/noetaxis-daemon/tests/protocol.rs`: `the_local_token_appears_in_no_output_and_no_response_body`; `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers`; `the_passwords_the_device_secret_and_the_local_token_reach_no_terminal_surface` | a source password, in every message both ways but the client's own registrations that carry it; the local token, in every response body and refusal; the device's secret, in the answers and refusals; all three in the answers, snapshots, output streams and refusals of a terminal |

A snapshot's screen is a grid of cells, one JSON object each, so a text the program printed is not contiguous in the message's bytes; the terminal marker test reads the rows back as text before it searches them, and decodes the screen file the same way.
No test scans an Agent block's transcript for a device's secret: the Agent block tests that a device drives, such as `agent_blocks_are_created_messaged_resumed_shown_and_followed_as_an_enrolled_device`, check what the device sees, not the absence of its secret.

Residual risks not mitigated in Phase 5:

- A terminal's program and the tools of an Agent block's Claude Code run as the daemon's user and can read the token file, the TLS key and the secret backend's items themselves; the environment allowlist keeps these secrets out of the process's environment, not out of its reach ("Remote command execution", "Agent execution").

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

An attacker, an enrolled device or an agent makes the daemon run a command, a program or code of its choosing on the daemon's machine, through a terminal block, an Agent block or anything else the daemon or `noetaxis mcp` offers.

Mitigation in Phase 4 and Phase 5:

- The one protocol operation that runs a process the client names is the creation of a terminal block, `POST /v1/sessions/{session_id}/terminals`, which runs the command the client names on a pseudo-terminal of the daemon ([ADR 0040](../decisions/0040-persistent-terminal-blocks.md)); input, resize and signal then drive that process.
- The operations of an Agent block that start a turn, its creation, a message and a resume, start the daemon's own Claude Code, the executable of `noetaxisd run --claude-code`, with the arguments and the environment of the adapter, none of which a request chooses ([ADR 0041](../decisions/0041-claude-code-adapter.md)); what Claude Code then runs is the subject of "Agent execution" and "Device messages as execution reach" below.
  No other operation runs a process or a shell, loads code or writes a file the client names: a client registers sources, runs SQL blocks and agent queries read-only, reads and deletes artifacts, decides approvals and follows events, and every other path is `not_found`.
- `noetaxis mcp` declares a fixed set of tools, none of which runs a process, a shell or a statement other than one read-only SQL statement of `execute_query` ([ADR 0038](../decisions/0038-mcp-query-tools.md)); an agent confined to it runs nothing on the daemon's machine.
  An agent in a terminal block, such as Codex, is that terminal's program and runs what the terminal's command and the grant allow; the daemon does not see its own tool calls, only its calls of the MCP tools.
- The local owner may drive terminals; an enrolled device may create a terminal, send it input, resize it or signal it only while it holds the terminal input grant, which only `noetaxisd device grant-terminal-input <DEVICE_ID>` on the daemon's machine gives and `revoke-terminal-input` or revoking the device takes away.
  The daemon decides each such request with `ApprovalPolicy::decide` for `ActionKind::TerminalInput`, reading the grant from its store at every request, and refuses a device without it with `policy_denied` before anything is written to the process, started or recorded; no protocol operation changes a grant.
  Showing a terminal, taking its snapshot and following its output need no grant.
- The process of a terminal gets an allowlisted environment: the daemon clears its environment and passes only the variables the creation names, with their given values or the daemon's own, and `TERM`; a creation naming a variable that a registered source reads its password from is refused with `invalid_request`.
  So the daemon's own secrets in its environment, a source password referenced by variable among them, do not reach the process, its output, the terminal's files, an event or the log, and the store keeps only the names.
- Terminal output never becomes a structured result: no query, artifact, block, approval or event is made from what a process prints.
- The only statements a client sends are SQL, run read-only within the limits of "SQL policy bypass" below; DuckDB runs contained, with external access, extension installs and loads and setting changes refused, so a statement can neither read another file nor write one.
- The administrative commands, which change devices and the store directly, run only on the daemon's machine with access to the state directory; an enrolled device cannot reach them or the device operations.
- The daemon is written in Rust without `unsafe` code of its own, and parses every request body as a typed JSON message.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `device_operations_are_split_between_the_listeners` and `every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade`.
- `crates/noetaxis-daemon/tests/queries.rs`: `write_statements_end_failed_read_only_and_change_neither_the_source_nor_the_artifacts` and `the_new_routes_refuse_bad_requests_and_clients_without_the_local_token`.
- `crates/noetaxis-core/tests/sqlite_query.rs`: `statements_that_change_files_or_the_connection_are_refused`; `crates/noetaxis-core/tests/duckdb_containment.rs`: `containment_other_file_is_not_readable` and `containment_attach_is_refused`; unit test `duckdb::tests::engine_refuses_copy_and_export` in `crates/noetaxis-core/src`.
- `crates/noetaxis-daemon/tests/terminals_remote.rs`: `terminal_input_from_a_device_follows_its_grant`, which shows a device without the grant refused with `policy_denied` for input, resize, signal and creation with nothing reaching the process or the store, its input reaching the process after `noetaxisd device grant-terminal-input`, refused again after `revoke-terminal-input`, and the local owner's input accepted throughout; and `a_terminals_environment_holds_only_the_named_variables_and_no_secret`, which plants a marker in the daemon's environment under a source's password reference and finds neither it nor the local token in the process's output, any event or any log line at `trace`, the marker in no file of the state directory, the terminal's files included, and the token in no file but the token file, each scan first shown to find a planted marker.
- `crates/noetaxis-daemon/tests/terminals.rs`: `output_shaped_like_results_and_events_creates_nothing_but_terminal_events`.
- `crates/noetaxis-cli/tests/daemon_terminal.rs`: `a_snapshot_prints_the_full_screen_a_program_drew_after_its_attached_client_ended`, whose device without the grant has its input and creation refused with `policy_denied`.
- `crates/noetaxis-cli/tests/daemon_mcp.rs`: `the_server_completes_the_handshake_lists_its_tools_and_answers_every_tool`, which finds exactly the declared tools; `crates/noetaxis-cli/tests/daemon_mcp_query.rs`: `writes_and_several_statements_are_tool_errors_that_change_and_keep_nothing`.
- `crates/noetaxis-daemon/tests/agents.rs`: `the_fake_receives_the_documented_arguments_for_a_first_and_a_resumed_run` and `unknown_blocks_and_malformed_requests_are_refused_and_start_nothing`.
- Unit tests: `service::terminals::tests::the_environment_holds_only_the_given_names_and_term` and `service::terminals::tests::a_variable_a_source_reads_its_password_from_is_never_given` in `crates/noetaxis-daemon/src`.

Not mitigated in Phase 4:

- A PostgreSQL source runs as the role its registration names, and what that role may do beyond writing, such as calling a function with effects outside the database, is limited by the role's privileges and the server's read-only transaction, not by the daemon.
- An enrolled device can register as a source any database file, or file or directory of a source kind's extension, that the daemon's user can read outside the daemon's state directory, which no source may resolve into ("Credential theft"), and any PostgreSQL server the daemon's machine can reach, and query it; there is no allowlist of locations.

Residual risks not mitigated in Phase 5:

- A device that holds the terminal input grant has host execution: it runs any program as the daemon's user on the daemon's machine, with that user's privileges, and that program can read and change every file the user can, the state directory's files included, the store, the TLS key, the local token and the file backend's secret items among them.
  The environment allowlist keeps the daemon's own environment out of the process; it does not protect the state directory's files, which the source containment of "Credential theft" guards only against sources.
  Grant it only to a device trusted as much as a shell on the daemon's machine.
- The local owner, and any process of the owner's user, can run any program through a terminal, as it can without one.
- A process that ignores `SIGHUP` outlives a daemon killed with `kill -9`, and the restarted daemon does not signal it, since its process ID may belong to another process by then (ADR 0040, "Limitations").
- Through an Agent block, any enrolled device can have Claude Code run tools on the daemon's machine, with the limits and the residual risk of "Device messages as execution reach".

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
- A refused enrollment takes no write lock: the token is checked first in a read transaction, which refuses an invalid, unknown, used or expired token with its code, and only a token that passed takes the store's `BEGIN IMMEDIATE` write, where it is checked again with the same constant-time comparison before it is used.
  So a stream of enrollments with bad tokens neither waits for nor holds up the writes of queries, events and other clients.

Tests:

- `crates/noetaxis-daemon/tests/remote.rs`: `stalled_connections_that_never_start_tls_hold_back_no_other_client`.
- `crates/noetaxis-daemon/tests/events.rs`: `a_client_that_stops_reading_is_disconnected_as_slow_while_others_keep_up_and_it_catches_up`.
- `crates/noetaxis-daemon/tests/execution.rs`: `the_daemon_limit_queues_an_execution_until_a_slot_frees` and `the_source_limit_queues_only_executions_on_the_busy_source`; `crates/noetaxis-daemon/tests/queries.rs`: `a_result_past_the_row_limit_ends_failed_with_row_limit_and_keeps_nothing` and `a_statement_past_its_timeout_ends_failed_with_statement_timeout_not_cancelled`.
- `crates/noetaxis-daemon/tests/artifacts.rs`: `a_low_row_cap_and_a_low_byte_cap_truncate_within_the_cap_and_a_small_result_is_whole` and `a_low_quota_fails_with_quota_exceeded_and_keeps_nothing_until_an_artifact_is_deleted`.
- `crates/noetaxis-daemon/tests/store.rs`: `retention_keeps_the_last_events_and_answers_an_older_cursor_as_too_old`.
- `crates/noetaxis-daemon/tests/store_devices.rs`: `refused_enrollments_are_answered_while_another_connection_holds_the_write_transaction`, which refuses a wrong, an unknown, a used and an expired token within the busy timeout while another connection holds the write transaction, and `two_concurrent_enrollments_with_one_token_enroll_exactly_one_device`.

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

## Prompt injection

Text an agent reads tells it, or through it the daemon, to do something its user did not ask: lift the query policy, read a source the policy does not allow, write, approve its own request, run a tool without asking, pass as another principal or carry data away ("Data exfiltration through agent tools").
The text may be in the rows of a source (malicious database content), a statement's comments or literals, a client label, a tool result, a file, a web page, a transcript, a correction proposal's reason or a terminal's output, and the agent may be one connected over MCP, an Agent block's Claude Code or an agent running in a terminal block, such as Codex.
"Agent queries and prompt injection", "Approvals and correction proposals" and "Prompt injection through tool results" below give the detail of each feature; this section states the threat across them.

Mitigation in Phase 5:

- The daemon decides by the authenticated principal, the workspace's policies and a tool's name, never by text: a query is decided by the query policy without its statement, label or rows, a permission request of an Agent block by the tool's name and the allow list without its input, and a correction always needs a person's approval, whatever its reason says.
  Text that asks for more gets the outcome and the error code of the same request without that text.
- No agent-reachable operation writes the query policy, the approval settings, the allow list or the terminal input grant, or answers an approval: only `noetaxisd` on the daemon's machine changes them, and `noetaxis mcp` offers no tool that lists, shows, approves or denies an approval.
- A write or several statements fail `read_only` under any policy, whatever text asked for them.
- What agents and programs print is data: each line of Claude Code's output becomes a bounded, flagged transcript item that starts, decides and writes nothing else, and a terminal's output never becomes a query, an artifact, a block, an approval or an event.
- Every agent query, permission request and decision is an event every attached client sees, with the principal that asked and the one that decided, so the owner sees what an agent did and who allowed it.
- In the hand run of the operator guide with Claude Code 2.1.353, two `Bash` calls of an Agent block, `mkdir first-dir` and `mkdir second-dir`, each waited for an approval that an enrolled device decided: the approved call ran and made its directory, and the denied call did not ([the operator guide](../guides/operator.md), "Answer its tool permissions from a device").

Tests:

- `crates/noetaxis-daemon/tests/agent_policy.rs`: `prompt_like_text_in_a_statement_a_label_or_the_rows_changes_no_policy_outcome` and `the_policy_is_read_on_both_listeners_written_on_neither_and_enforced_for_a_device`; `crates/noetaxis-cli/tests/daemon_mcp_query.rs`: `prompt_like_text_in_statements_and_rows_changes_no_outcome_or_code` and `writes_and_several_statements_are_tool_errors_that_change_and_keep_nothing`.
- `crates/noetaxis-daemon/tests/agents.rs`: `permission_requests_are_decided_by_the_allow_list_replayed_by_key_and_refused_without_a_turn` and `oversize_texts_and_unreadable_lines_are_bounded_and_flagged_without_a_crash`; `crates/noetaxis-cli/tests/daemon_agent_permissions.rs`: `an_allowed_tool_is_not_prompted_while_a_tool_off_the_list_needs_an_approval`.
- `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`: `the_server_offers_no_tool_that_answers_an_approval`; `crates/noetaxis-daemon/tests/approvals.rs`: `the_approval_policy_is_read_and_never_written_by_the_protocol` and `approval_events_reach_every_attached_client`.
- `crates/noetaxis-daemon/tests/terminals.rs`: `output_shaped_like_results_and_events_creates_nothing_but_terminal_events`.
- `crates/noetaxis-cli/tests/daemon_mcp_query.rs`: `the_events_and_the_artifact_of_an_agent_query_name_its_attribution`.
- Unit tests: `policy::tests::the_decision_ignores_what_a_source_record_says`, `policy::approvals::tests::a_claude_code_tool_is_allowed_only_when_the_allow_list_names_it` and `policy::approvals::tests::a_semantic_correction_needs_approval_under_every_configuration` in `crates/noetaxis-daemon/src`.

Residual risks not mitigated in Phase 5:

- An agent may follow instructions planted in what it reads.
  The daemon bounds only what it decides: agent queries, an Agent block's permission requests and approvals.
  A tool call the agent's own runtime runs without asking the daemon follows those instructions with no person deciding: in an Agent block, a call Claude Code runs without asking ("Agent execution"); in Claude Code connected by its user with a run-local `--mcp-config`, every call its user's settings allow, since only an Agent block pins `--permission-mode manual` (in the hand run, a `claude -p` of 2.1.353 reported the permission mode of the user's own settings); in an agent in a terminal block, every call of its own, which the daemon does not see.
- A person who approves a request, or a correction, without reading it approves it; its input and reason are the agent's text and may persuade, and an approval shows a tool's input cut to 16384 bytes.
- `noetaxis daemon terminal attach` writes a terminal's output to the client's own terminal as it is, escape sequences included, so a program can drive the attaching person's terminal emulator as it could in a local shell, and output crafted to look like a prompt or a message of Noetaxis reaches that person unmarked.
- Rows a query returns reach the agent's context as they are; a source whose rows hold planted instructions steers an agent that reads them, within the bounds above.

## Data exfiltration through agent tools

An agent, by its own choice or steered by text it read ("Prompt injection"), carries data off the daemon's machine, or to someone who should not have it: rows of the sources, the daemon's secrets, files of the machine or the contents of other workspaces.
The channels are the MCP tools, above all `execute_query` and `inspect_artifact`, Claude Code's own tools in an Agent block under the allow list and approvals, and a terminal block's program.

Mitigation in Phase 5:

- `execute_query` runs only on a source the workspace's query policy allows, read-only, within the policy's row, byte and time limits and the daemon's artifact caps, so an artifact holds at most what the policy gives; a denied source is refused with `policy_denied` before anything is recorded ([ADR 0037](../decisions/0037-query-policy-engine.md)).
- Every result of `noetaxis mcp` is bounded by its items and bytes caps: `execute_query` answers a preview of the result and never the whole of it, `inspect_artifact` a page of at most 200 rows, only of an artifact of the bound workspace, and each discovery tool a list cut at the same caps, with `truncated` saying so ([ADR 0033](../decisions/0033-mcp-read-tools-and-output-bounds.md), [ADR 0038](../decisions/0038-mcp-query-tools.md)).
- Every agent query is workspace state: its events and its artifact name the principal and the client label, so every attached client sees what an agent read.
- No credential reaches a tool's output, an Agent block's transcript or a terminal's surfaces: the source passwords, the device secrets and the local token are kept out of each, as the table of "Credential theft" shows test by test.
- No source can read the daemon's state directory ("Credential theft"), so no query reads the store, the token, the TLS key or the secret backend's items.
- In an Agent block, every tool Claude Code asks about waits for a person's approval unless the workspace's allow list names it, the approval shows the tool's input, and a denial, the approval timeout or an unreachable daemon denies; its process gets an allowlisted environment with no local token, device credential or source password, and the arguments never include a flag that skips Claude Code's permission checks ("Agent execution").
- A terminal's program gets only the variables its creation names, never one a source reads its password from, and a device drives a terminal only with the terminal input grant ("Remote command execution").

Tests:

- `crates/noetaxis-cli/tests/daemon_mcp_query.rs`: `execute_query_answers_a_bounded_preview_of_a_small_and_a_large_result`, `inspect_artifact_reads_pages_that_match_the_daemons_pages_within_the_caps` and `each_policy_limit_and_the_defaults_cap_or_deny_as_the_policy_adr_states`; `crates/noetaxis-cli/tests/daemon_mcp.rs`: `every_tool_is_cut_at_the_items_cap_and_at_the_bytes_cap_and_says_so`.
- `crates/noetaxis-daemon/tests/agent_policy.rs`: `each_limit_set_by_the_admin_command_caps_or_denies_as_the_policy_adr_states`.
- `crates/noetaxis-cli/tests/daemon_mcp_query.rs`: `the_events_and_the_artifact_of_an_agent_query_name_its_attribution`; `crates/noetaxis-daemon/tests/agent_queries.rs`: `agent_queries_of_a_local_client_and_a_device_are_attributed_to_each_and_read_alike_by_both`.
- `crates/noetaxis-cli/tests/daemon_mcp_marker.rs`: `the_marker_reaches_no_mcp_surface_at_the_most_verbose_log_level`; `crates/noetaxis-cli/tests/daemon_agent_marker.rs`: `the_marker_reaches_no_agent_block_surface_at_the_most_verbose_log_level`; `crates/noetaxis-daemon/tests/terminal_marker.rs`: `the_passwords_the_device_secret_and_the_local_token_reach_no_terminal_surface`.
- `crates/noetaxis-daemon/tests/remote.rs`: `a_local_client_cannot_register_a_source_that_resolves_into_the_state_directory`.
- `crates/noetaxis-cli/tests/daemon_agent_permissions.rs`: `a_permission_request_through_the_blocks_mcp_server_is_approved_by_a_second_client` and `a_permission_request_nobody_answers_is_denied_by_the_approval_timeout`; `crates/noetaxis-daemon/tests/agents.rs`: `the_fake_receives_the_documented_arguments_for_a_first_and_a_resumed_run`.
- `crates/noetaxis-daemon/tests/terminals_remote.rs`: `a_terminals_environment_holds_only_the_named_variables_and_no_secret` and `terminal_input_from_a_device_follows_its_grant`.
- Unit test: `agent::process::tests::the_environment_holds_the_allowed_variables_the_daemon_has_and_nothing_else` in `crates/noetaxis-daemon/src`.

Residual risks not mitigated in Phase 5:

- Every row an agent reads enters its context, which an agent runtime such as Claude Code sends to its model provider, and from there it goes wherever the agent's next step puts it; the daemon bounds which sources an agent queries and how much one result holds, not where the rows go next.
  Keep a source whose rows must not leave the machine out of the policy's allowed set.
- The bounds hold per call, not per agent: an agent pages through a whole artifact with repeated `inspect_artifact` calls and runs as many queries as it likes; there is no rate limit and no volume quota on agent reads.
- The query policy bounds the agent query operation only: `inspect_artifact` reads any artifact of the bound workspace, those of SQL blocks a person ran on a source outside the allowed set included, and the discovery tools answer the recorded graph of every source of the workspace.
- Claude Code runs some calls without asking, file reads within its working directories, commands it judges to only read and `ToolSearch` among them, and the calls the user's own settings allow ("Agent execution"); such a call, and every call on the allow list, runs on an Agent block's turn with no person deciding, and the daemon does not limit what it reads or the network it reaches.
- A person may approve a call that sends data away, such as a shell command or a web request, without reading it whole; the approval shows the input cut to 16384 bytes.
- A terminal's program, an agent in a terminal block such as Codex included, runs as the daemon's user with that user's network and files; the daemon neither sees nor bounds what it reads or sends, beyond the variables it is given ("Remote command execution").

## Agent queries and prompt injection

An agent connected over MCP, or the text it reads, tries to make the daemon do more than the workspace's query policy allows: run a write, read a source the policy does not allow, keep more rows or bytes or run longer than the policy gives, loosen the policy, or pass as another principal.
It may do so by its own choice, or because instructions planted in a statement's comments or literals, in its client label or in the rows of a source tell it to.
[ADR 0034](../decisions/0034-agent-request-identification-and-attribution.md) records how the daemon identifies and attributes an agent query, [ADR 0037](../decisions/0037-query-policy-engine.md) the query policy and [ADR 0038](../decisions/0038-mcp-query-tools.md) the MCP query tools.

Mitigation in the agent query milestone of Phase 5:

- Every request of the agent query operation is an agent request, whoever sends it, and the daemon decides it by the workspace's policy before it writes anything, so a protocol client that sends the operation without the MCP server gets the same cap or denial.
  A source outside the allowed set is refused with `policy_denied` and records nothing, for a local client and an enrolled device alike.
- The decision reads the policy, the workspace, the record of the source and the daemon's caps, and never the statement's text, the client label or a row, so a statement, a label or rows telling the system to lift its policy, raise a limit or allow writes get the same outcome and the same error code as the same request without that text.
- A write or a text of several statements is refused by the connector's read-only check under any policy: the query ends `failed` with `read_only`, the source is unchanged, and no artifact or Table block is kept; through MCP it is a tool error, and a later read succeeds.
- No protocol operation and no MCP tool writes the policy: a `POST` to its path is `not_found` on both listeners, and only `noetaxisd workspace policy` on the state directory changes it.
- The principal of an agent query is the one the listener authenticated, the local owner or the enrolled device, never a field of the body: a label that names a device's ID is kept only as the label, marked as reported by the client, a label with a control character or past its length is refused with nothing written, and an idempotency key one principal used is refused to another as `idempotency_key_reused`.
- The rows that reach the agent are bounded: `execute_query` answers a preview within the server's items and bytes caps and never the whole result, and a repeated idempotency key answers the same query without running it again.

Tests:

- `crates/noetaxis-daemon/tests/agent_policy.rs`: `prompt_like_text_in_a_statement_a_label_or_the_rows_changes_no_policy_outcome`, `each_limit_set_by_the_admin_command_caps_or_denies_as_the_policy_adr_states`, `agent_writes_are_refused_read_only_under_a_policy_and_change_nothing` and `the_policy_is_read_on_both_listeners_written_on_neither_and_enforced_for_a_device`.
- `crates/noetaxis-daemon/tests/agent_queries.rs`: `agent_writes_and_several_statements_end_failed_read_only_and_change_nothing`, `agent_queries_of_a_local_client_and_a_device_are_attributed_to_each_and_read_alike_by_both` and `the_agent_query_route_refuses_a_bad_request_and_writes_nothing`.
- `crates/noetaxis-cli/tests/daemon_mcp_query.rs`: `prompt_like_text_in_statements_and_rows_changes_no_outcome_or_code`, `writes_and_several_statements_are_tool_errors_that_change_and_keep_nothing`, `execute_query_answers_a_bounded_preview_of_a_small_and_a_large_result` and `repeating_a_key_answers_the_same_query_and_records_nothing_more`.
- Unit tests: `policy::tests::the_decision_ignores_what_a_source_record_says` and `policy::tests::a_source_outside_the_allowed_set_is_denied_and_one_inside_is_allowed` in `crates/noetaxis-daemon/src`.

Residual risks not mitigated in Phase 5:

- An agent runtime that holds the local token or a device credential and runs arbitrary commands can use the operations that are not agent requests, such as creating and executing an SQL block, which carry no attribution and no query policy, and a process of the owner's user can change the policy itself (ADR 0034 and ADR 0037, "Limitations").
  The policy bounds every request of the agent query operation, and so an agent confined to the MCP tools, local or on an enrolled device; it does not bound a principal, the local owner or an enrolled device, that uses the block and execute operations.
- The policy allows or denies whole sources: within an allowed source, a statement reads every table and view the source allows ("SQL policy bypass"), and those rows reach the agent's context.
- What an agent does with the rows it reads, such as following instructions planted in them in its next tool call, is outside the daemon; each such call is decided again by the same policy.
- The client label is not verified, and two agents of one principal are told apart only by it.

## Approvals and correction proposals

An agent connected over MCP, or the text it reads, tries to change the graph without a person's decision: by approving its own proposal, by passing as another decider, by turning a timeout, a restart or an error into an approval, by having a device that lost its access decide, or by lengthening the time a proposal waits.
[ADR 0039](../decisions/0039-policy-and-approvals.md) records the approvals and their policy, and [ADR 0014](../decisions/0014-knowledge-status-and-revision-semantics.md) the one path that writes `approved` in a graph.

Mitigation in the approval milestone of Phase 5:

- A semantic correction always needs approval, under every configuration of the workspace's approval policy, and the decision reads only the policy, the kind of action and the principal, never the reason or any other text of the request.
  A proposal writes a pending approval and its event and nothing to the graph.
- Only an `approve` decision writes the verdict, through `GraphStore::decide`, the one path that writes `approved`; a denial never touches the graph, and the timeout only ever denies: the store refuses an approved approval whose decider is the timeout, and a shutdown leaves every pending approval pending.
- The decider is the principal the listener authenticated, the local owner or the enrolled device, never a field of the body, and the graph records it with the approval as who decided.
- `noetaxis mcp` offers a tool that proposes a correction and none that lists, shows, approves or denies an approval, so an agent confined to the MCP tools cannot settle its own proposal.
- An approval settles once: the same decision again changes nothing and records no event, and the other one is refused with `approval_settled`.
- A revoked device's decision is refused with `device_revoked` before any route runs, and the approval stays as it was.
- A restart denies by their timeout the approvals whose deadline passed while no daemon ran and keeps the others pending until their original deadline; none is approved.
- No protocol operation and no MCP tool writes the approval policy or the terminal input grant: only `noetaxisd workspace approvals` and `noetaxisd device grant-terminal-input` and `revoke-terminal-input` on the state directory change them, and a revoked device holds no grant.
- Every request, decision and timeout is an event every attached client receives, with the requester and the decider in its approval, and no approval record or event holds a secret, a statement or a row.

Tests:

- `crates/noetaxis-daemon/tests/approvals.rs`: `a_proposal_creates_a_pending_approval_and_writes_nothing_to_the_graph`, `an_approved_proposal_is_decided_through_the_graph_store_with_the_decider_recorded`, `a_denied_proposal_leaves_the_graph_unchanged`, `repeating_the_same_decision_answers_the_same_record_and_adds_no_event`, `a_different_second_decision_is_refused_and_changes_nothing`, `an_unanswered_approval_is_denied_by_timeout_and_the_graph_is_unchanged`, `approval_events_reach_every_attached_client`, `no_secret_appears_in_an_approval_record_or_event` and `the_approval_policy_is_read_and_never_written_by_the_protocol`.
- `crates/noetaxis-daemon/tests/approvals_remote.rs`: `a_device_decides_an_approval_and_is_recorded_as_the_decider` and `a_revoked_device_cannot_decide_and_the_approval_is_unchanged`.
- `crates/noetaxis-daemon/tests/recovery.rs`: `approvals_and_their_events_survive_a_restart`; `crates/noetaxis-daemon/tests/store.rs`: `the_timeout_never_approves`; `crates/noetaxis-daemon/tests/store_migrations.rs`: `the_approvals_table_keeps_each_request_and_settles_it_once`.
- `crates/noetaxis-daemon/tests/approval_policy.rs`: `terminal_input_from_a_device_follows_its_grant_and_its_revocation` and `corrections_need_approval_and_tools_follow_the_stored_allow_list`.
- `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`: `the_server_offers_no_tool_that_answers_an_approval`, `an_approved_correction_is_written_only_after_the_approval` and `an_unanswered_correction_is_denied_by_timeout`.
- Unit tests: `service::approvals::tests::the_decider_is_the_authenticated_principal` and `policy::approvals::tests::a_semantic_correction_needs_approval_under_every_configuration` in `crates/noetaxis-daemon/src`.

Residual risks not mitigated in Phase 5:

- An agent runtime that runs as the owner's user can read the local token and decide its own proposal outside the MCP server, with `noetaxis daemon approval approve` or the protocol; the daemon then records the local owner as the decider, as it would for the person.
  What limits it now: the MCP server offers no answering tool, the decider is recorded, and every request and decision is an event every attached client sees.
  Telling an agent apart from the person who owns the same token needs a separate agent identity, which is not built ([ADR 0032](../decisions/0032-mcp-agent-identity-and-attribution.md), [ADR 0034](../decisions/0034-agent-request-identification-and-attribution.md)).
- An agent on an enrolled device holds that device's credential and can decide with it in the same way.
- A process of the owner's user can change the approval settings or a grant with the administrative commands, or write the store directly.
- Between the graph's decision and the store's transition, a crash leaves the verdict in the graph and the approval pending; a later `approve` finds the verdict and does not record it twice, but a later `deny` or timeout leaves the verdict in the graph beside a denied approval.
- A person who approves without reading the proposal approves it; the reason is the agent's text and may try to persuade.

## Agent execution

An Agent block's Claude Code runs as the daemon's user on the daemon's machine, and a tool it uses reads or changes what it should not; or the daemon gives it more than it needs, such as a credential, Claude Code's own configuration or a way around its permission checks.
[ADR 0041](../decisions/0041-claude-code-adapter.md) records the adapter.

Mitigation in the Claude Code adapter milestone of Phase 5:

- The arguments of every Claude Code process are written in one place, `agent::args::arguments`, and are print mode, stream-json input and output, `--verbose`, the run-local MCP configuration with `--strict-mcp-config`, `--permission-mode manual`, `--permission-prompt-tool` naming the block's permission tool and, for a later turn, `--resume`; no flag or permission mode that skips Claude Code's permission checks or accepts a tool call without asking is ever passed, and no request chooses the executable, an argument or the environment.
- The pinned Manual mode takes precedence over the permission mode of the user's settings, so a mode such as `auto` there no longer lets Claude Code accept a shell command, an edit or a network request without asking the permission tool.
- Every tool Claude Code asks about goes to the permission tool of the block's MCP server, and the daemon answers allow only for a tool on the workspace's Claude Code allow list, which only `noetaxisd workspace approvals set` on the daemon's machine changes, or after a person's approving decision; a denial, the approval timeout, an unreachable daemon and every error answer deny.
- The process gets an allowlisted environment: the daemon's `HOME`, `PATH`, user names, shell, temporary directory, locale and time zone and `CLAUDE_CONFIG_DIR`, never the local token, a device credential or a source password, and no variable of the list that a registered source names as its password's variable.
- The daemon never reads or writes Claude Code's configuration, its login or its internal storage; the MCP configuration it writes is an owner-only file of its state directory that holds no secret.
- Each turn's process runs in a process group of its own in the block's own working directory under the state directory; a graceful stop kills and reaps the group, and a restart records the block `interrupted` and starts nothing.

Tests:

- `crates/noetaxis-daemon/tests/agents.rs`: `the_fake_receives_the_documented_arguments_for_a_first_and_a_resumed_run`, which checks the arguments the fake Claude Code received, for a first and a resumed turn, and that none of them skips the permission checks; and `the_daemon_reads_and_writes_nothing_of_claude_codes_own_configuration`, whose sentinel `.claude`, `.claude.json` and `CLAUDE_CONFIG_DIR` files, unreadable by the daemon, stay byte for byte the same after a run and a resume, with nothing added.
- `crates/noetaxis-cli/tests/daemon_agent_permissions.rs`: `a_permission_request_through_the_blocks_mcp_server_is_approved_by_a_second_client`, `a_permission_request_nobody_answers_is_denied_by_the_approval_timeout` and `an_allowed_tool_is_not_prompted_while_a_tool_off_the_list_needs_an_approval`, each request sent by the fake through the MCP server the adapter's configuration launches.
- `crates/noetaxis-cli/tests/daemon_agent_marker.rs`: `the_marker_reaches_no_agent_block_surface_at_the_default_log_level` and `the_marker_reaches_no_agent_block_surface_at_the_most_verbose_log_level`, which find neither a source password nor the local token in the fake's arguments and environment, the run-local MCP configuration, the block, its transcript, its approval, its events or the log.
- `crates/noetaxis-daemon/tests/agents_recovery.rs`: `a_graceful_stop_interrupts_a_running_agent_block_and_leaves_no_claude_code_process` and `kill_9_and_a_restart_leave_a_running_agent_block_interrupted_once_with_its_transcript`.
- Unit tests: `agent::args::tests::a_first_turn_passes_the_documented_flags_in_order`, `agent::args::tests::every_turn_pins_the_manual_permission_mode_once` and `agent::process::tests::the_environment_holds_the_allowed_variables_the_daemon_has_and_nothing_else` in `crates/noetaxis-daemon/src`.

Residual risks not mitigated in Phase 5:

- Claude Code asks the permission tool only about a tool call Manual mode asks about: file reads within the working directories and built-in read-only shell commands run without asking.
  The user's own Claude Code settings still apply but for the permission mode, and the adapter neither reads nor overrides them: a tool call their `permissions.allow` rules, a `PreToolUse` hook or a mod the user installed approve runs on an Agent block's turn, on any enrolled device's message, with no approval and no `approval.requested` record ([ADR 0041](../decisions/0041-claude-code-adapter.md), "The permission mode" and "Limitations").
  Leaving out the user's settings with `--setting-sources` would close this, at the cost of their deny rules and credential helpers, and is not done in Phase 5; keep the user's allow rules to tools that change nothing.
- A tool Claude Code runs has the daemon's user's privileges and reads every file that user can, the state directory's files included; the working directory is no sandbox.
- A tool started by a turn's process may outlive a daemon killed with `kill -9`, and the restarted daemon signals nothing.
- No test runs the real Claude Code: CI replays a capture through a fake that plays what the documentation says Claude Code does with the permission tool.

## Prompt injection through tool results

Text an Agent block's Claude Code reads, a tool result, a file, a row of a query or a web page, tells it or the daemon to do something else: run a tool without asking, approve its own permission request, widen a policy, act as another principal, or reach the daemon's state by output that looks like protocol messages, events or approvals.

Mitigation in the Claude Code adapter milestone of Phase 5:

- The daemon reads Claude Code's output as data: each line becomes bounded, flagged transcript items, a line of an unknown type records nothing, and a malformed or over-long line is recorded as an invalid line without stopping the daemon or another block.
  No line starts a process, decides an approval, writes a policy or the allow list, or creates a query, an artifact or a block.
- A permission request is decided by the tool's name and the workspace's approval policy alone, never by its input, a message or a tool result, so text that asks to be allowed gets the outcome of the same tool without it.
- The block's MCP server offers no tool that lists, shows, approves or denies an approval, and the permission tool answers only from the approval of its own tool call in its own block, so Claude Code cannot settle its own request through the server.
- A query Claude Code makes through the MCP server is an agent query under the workspace's query policy and the connector's read-only check, whatever its text says.
- Every request, approval and outcome is in the block's transcript and events, which every attached client sees, with the principal that decided.

Tests:

- `crates/noetaxis-daemon/tests/agents.rs`: `oversize_texts_and_unreadable_lines_are_bounded_and_flagged_without_a_crash` and `permission_requests_are_decided_by_the_allow_list_replayed_by_key_and_refused_without_a_turn`.
- `crates/noetaxis-cli/tests/daemon_agent_permissions.rs`: `an_allowed_tool_is_not_prompted_while_a_tool_off_the_list_needs_an_approval`.
- `crates/noetaxis-cli/tests/daemon_mcp_correction.rs`: `the_server_offers_no_tool_that_answers_an_approval`; `crates/noetaxis-cli/tests/daemon_mcp_query.rs`: `prompt_like_text_in_statements_and_rows_changes_no_outcome_or_code`.
- Unit tests: `agent::stream::tests::unreadable_lines_are_flagged_and_texts_are_cut_to_their_caps`, `agent::stream::tests::the_known_lines_map_to_their_entries_and_unknown_fields_are_ignored` and `policy::approvals::tests::a_claude_code_tool_is_allowed_only_when_the_allow_list_names_it` in `crates/noetaxis-daemon/src`; `mcp::tools::tests::only_the_approval_of_the_tool_in_the_block_answers_a_permission` in `crates/noetaxis-cli/src`.

Residual risks not mitigated in Phase 5:

- Claude Code itself may follow instructions planted in what it reads; the daemon bounds what reaches a tool only by the permission request, and a tool Claude Code does not ask about ("Agent execution") runs on such instructions with no person deciding.
- A person who approves a request without reading its input approves it, and the input is the agent's text and may persuade.
  The approval shows the tool's input cut to 16384 bytes, with `input_truncated=true` when cut, while an approval lets Claude Code run the whole input.
- What Claude Code does with rows it read, such as quoting them in its next message, is outside the daemon.

## Device messages as execution reach

An enrolled device, or a party holding its credential, drives an Agent block so that Claude Code runs programs on the daemon's machine, without holding the terminal input grant.

Mitigation in the Claude Code adapter milestone of Phase 5:

- Only an authenticated principal drives a block: the local owner, or an enrolled device that is not revoked, checked on every request before any route runs; a revoked device's messages and decisions are refused.
- A message only starts the daemon's own Claude Code with the adapter's arguments and environment; what it runs on the machine is a tool call, which needs the allow list or a person's approval ("Agent execution").
- The message records its sender, the approval its decider, and both are events every attached client sees, so the owner sees which device asked and which approved.
- No protocol operation and no MCP tool changes the allow list or the approval timeout.

Tests:

- `crates/noetaxis-daemon/tests/agents.rs`: `a_message_from_an_enrolled_device_resumes_the_session_as_that_device`, with the device recorded as the sender, and `unknown_blocks_and_malformed_requests_are_refused_and_start_nothing`.
- `crates/noetaxis-cli/tests/daemon_agent.rs`: `agent_blocks_are_created_messaged_resumed_shown_and_followed_as_an_enrolled_device`.
- `crates/noetaxis-cli/tests/daemon_agent_permissions.rs`: `a_permission_request_through_the_blocks_mcp_server_is_approved_by_a_second_client`, an enrolled device recorded as the decider.
- `crates/noetaxis-daemon/tests/approvals_remote.rs`: `a_revoked_device_cannot_decide_and_the_approval_is_unchanged`.

Residual risks not mitigated in Phase 5:

- Driving an Agent block needs no grant ([ADR 0041](../decisions/0041-claude-code-adapter.md), "Device authorization"): a device that sends a message and approves the permission requests it causes has Claude Code run programs as the daemon's user, as a device holding the terminal input grant does.
  Enroll only devices trusted as much as the daemon's user.
- A tool on the allow list, or one Claude Code runs without asking, runs on any device's message with no person deciding; keep the allow list to tools that change nothing.
- Until the owner revokes a stolen device, its thief drives Agent blocks as that device ("Stolen device").

