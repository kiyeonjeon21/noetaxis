# ADR 0025: Remote transport and device authentication

Status: Accepted (2026-12-17)

## Context

[ADR 0019](0019-local-transport-and-local-authentication.md) gave `noetaxisd` one listener, on a loopback address, with a random local token in an owner-only file as its credential, and left remote access, with TLS, device enrollment and revocation, to a later milestone.
This is that milestone: a client on another machine, such as a laptop reaching the daemon on a desktop, works on the daemon's workspaces over session protocol version 1 as a local client does.

Reaching the daemon from another machine changes what the transport has to defend against.
The network is hostile, so traffic must be encrypted and the client must know it talks to the right daemon.
A loopback address no longer stands for the owner, and the local token, whose possession proves access to the owner's state directory, cannot travel to other machines without becoming a password that never changes.
Each remote client needs a credential of its own that the owner can take away, without a restart, when the client's machine is lost.
[The threat model](../security/threat-model.md) lists the threats and what this decision does about each.

The constraints: TLS through `rustls`, which the PostgreSQL connector already uses, and no cryptography of our own; never an unauthenticated listener on a non-loopback address; no client trusted for its network location; protocol changes additive within version 1; and the workspace `rust-version` 1.89.
The code is `crates/noetaxis-daemon/src/transport.rs`, `src/transport/tls.rs`, `src/transport/device.rs`, `src/tls_identity.rs`, `src/device_auth.rs`, `src/store/devices.rs`, `src/service/devices.rs` and the `device` commands of `src/main.rs`, `crates/noetaxis-protocol/src/remote.rs`, and `crates/noetaxis-cli/src/daemon_remote.rs`; the wire form is "Remote transport" and "Devices" of [docs/protocol/v1.md](../protocol/v1.md).

## Alternatives

### Transport

- **Open the local listener to other addresses, with the local token.**
  It would put the long-lived token of the owner on every device, in clear without TLS, with no way to take it from one device without changing it for all.
  Rejected.
- **No remote listener: reach the local listener through Tailscale, WireGuard or an SSH tunnel.**
  Each gives an encrypted, authenticated path between machines without new code in the daemon, and each is a good choice where it is already in place: with `ssh -L` the remote client reaches the loopback listener as a local one and reads the local token over the same SSH access, and with Tailscale or WireGuard the operator can keep the daemon's listener on loopback and forward to it.
  But each needs software, keys and administration outside noetaxis on both machines, binds access to a machine or a network account rather than to a device the daemon's owner enrolled and can revoke, and hands the device the owner's local token.
  Kept as documented alternatives, not built.
- **A second TCP listener that speaks only TLS, through `rustls` and `tokio-rustls`, with the same HTTP and WebSocket protocol as the local one.**
  Stock TLS clients connect, the router and the service are shared with the local listener, and the TLS stack is the one already in the dependency tree.
  This is the chosen option.

### How the client trusts the daemon's certificate

- **A certificate from the web PKI, by ACME or a public certificate authority.**
  A daemon on a personal machine usually has no public DNS name and no port an ACME validation can reach, and renewing would be a moving part of every installation.
  Rejected.
- **A private certificate authority whose root each client installs.**
  It needs a key ceremony, a trust store change on each client and rotation, for one server.
  Rejected.
- **A self-signed certificate whose SHA-256 fingerprint the client pins, learned at enrollment.**
  The owner hands each device the fingerprint in the same enrollment payload as the token, through a channel the owner trusts, so the first connection is already authenticated, with no trust on first use.
  This is the chosen option.

### How a device authenticates

- **Mutual TLS with client certificates.**
  It binds the credential to the TLS connection, but needs a certificate authority of the daemon, certificate signing at enrollment, renewal, and a way for a revocation to reach the TLS layer of the running daemon and the connections it already accepted, all of which this milestone would have to build and verify.
  Rejected for Phase 4, a non-goal of this milestone.
- **A per-device random secret sent over TLS as a bearer credential, kept by the daemon only as a hash and checked against the store on every request.**
  Each device has its own credential, the daemon can revoke one by a row in its store, and a check is a digest and a constant-time comparison.
  This is the chosen option.

### Hashing the secrets the store keeps

- **A password hash such as Argon2, scrypt or bcrypt, with a salt.**
  These defend secrets a person chose, which can be guessed, by making each guess slow, and the salt defends against precomputed tables and equal passwords.
  Neither applies to 256 bits drawn from the operating system's generator: no guess has a useful chance, no two secrets are equal, and no table can cover the space.
  A slow hash would only make every request slower and the daemon easier to overload.
  Rejected.
- **SHA-256 of the secret's text, without a salt.**
  This is the chosen option.

## Choice

### The remote listener

`noetaxisd run --remote-listen <ADDR>` binds a second TCP listener on `ADDR`, any address, port 0 letting the operating system choose (`RemoteListener::bind`).
Without the flag there is no remote listener, and the output of `run` is unchanged.
`--listen` keeps refusing a non-loopback address (`transport::check_loopback`), also beside `--remote-listen`.

The remote listener is served only by `transport::serve_remote`, which takes the rustls `ServerConfig` that `transport::server_config` builds from the state directory's TLS identity: the `aws-lc-rs` provider, `with_safe_default_protocol_versions` (TLS 1.2 and 1.3), no client authentication, and the single self-signed certificate with its key.
No code path serves the remote socket without the TLS acceptor, and no flag or setting turns TLS or the device check off.
Each accepted socket runs its handshake with `tokio_rustls::TlsAcceptor` in a task of its own under `HANDSHAKE_TIMEOUT` (10 seconds), so a peer that stalls or sends plain text ends its own connection and holds back neither the accept loop nor other clients.
A completed handshake gets the same HTTP/1.1 serving with upgrades and the same graceful shutdown as the local listener, through the remote router: every route of the local one but the device list and revoke, plus the enrollment, behind the device check.
The daemon accepts no TLS 1.3 early data, the rustls default it leaves unchanged, so no request can be replayed through 0-RTT.

Once bound, `run` writes the address to the owner-only file `remote-address` of the state directory, logs the address and the fingerprint at `info`, and prints `noetaxisd remote listen=<HOST:PORT> fingerprint=<SHA256>` right before its unchanged readiness line.
A graceful stop removes the file, and a run without a remote listener removes one an earlier run left, so an enrollment payload never names a listener that is gone.

### The certificate and its fingerprint

The daemon's TLS identity (`TlsIdentity::load_or_create`) is an ECDSA P-256 key pair and a self-signed certificate for it, with the subject alternative name `noetaxisd`, generated with `rcgen` through `aws-lc-rs`.
The key is kept as PEM in `tls-key.pem` and the certificate in `tls-certificate.pem`, both 0600 in the 0700 state directory.
Each is written in full to a staged file, synced and renamed into place, the key first, under an exclusive lock on `tls.lock`, so of two processes that need the identity first, one creates it and the other reads it, and both end with one certificate; a certificate whose key is gone is an error, never a silent new identity.
The first `noetaxisd device token` or `noetaxisd run --remote-listen` creates it, and every later use reads it back, so the fingerprint survives restarts and an enrolled device keeps its pin.

The fingerprint is the SHA-256 digest of the certificate's DER encoding in lowercase hexadecimal, 64 characters.
It is not a secret: it is printed in the enrollment payload, the `remote` line of `run` and the log.

The client (`crates/noetaxis-cli/src/daemon_remote.rs`) builds its rustls `ClientConfig` with a certificate verifier of its own, `PinnedCertificate`, as the only verifier.
It accepts the end-entity certificate when the SHA-256 digest of its DER encoding equals the pinned fingerprint, all 32 bytes compared with `subtle`, and ignores the certificate's names, validity period and issuer; it delegates the TLS 1.2 and TLS 1.3 handshake signature checks to rustls' `verify_tls12_signature` and `verify_tls13_signature` with the provider's algorithms, so the server still proves it holds the pinned certificate's key.
A certificate with another fingerprint fails the handshake before any request or credential is sent, with an error that names the certificate fingerprint mismatch; there is no fallback to the web PKI or to plain text.

### Device identity and secret

A device has a `dev_` ID minted by the store's ledger ([ADR 0018](0018-identity-format-and-event-sequence.md)) and a secret of 32 bytes from `getrandom`, 256 bits, written as 64 lowercase hexadecimal characters, like the local token (`device_auth::random_hex`).
The store keeps the SHA-256 digest of the secret in `devices.secret_hash`, a column migration step 5 adds, held to 32-byte BLOBs by a `CHECK` and never changed after enrollment by a trigger; the secret itself is written nowhere by the daemon.
The device presents `Authorization: Device <device_id>.<secret>` on every request of the remote listener.
The daemon looks the device up by its ID and compares the digest of the presented secret with the stored digest with `subtle`'s constant-time comparison; an ID that is malformed or unknown is compared against a fixed dummy digest, so it costs the same work as a wrong secret, and both get the same `unauthenticated` answer.
Only the right secret of a revoked device gets `device_revoked`.

### Enrollment tokens and the payload

`noetaxisd device token [--ttl <DURATION>]` mints an `enr_` ID and draws a token whose text is that ID, a `.`, and 64 lowercase hexadecimal characters of 32 random bytes, so the store finds a presented token by its ID; the store keeps only the SHA-256 digest of the whole text, with when it was issued and when it expires.
The lifetime is 10 minutes by default and at most 24 hours, above zero.
The command prints one line, the enrollment payload, `noetaxis-enroll/1/<TOKEN>/<FINGERPRINT>[/<HOST:PORT>]`, printable ASCII without spaces, with the remote listener's address when the state directory's `remote-address` file exists.
An unspecified address, such as `0.0.0.0:<PORT>` or `[::]:<PORT>` of a listener bound to every interface, names no host another machine can reach, and a device that connected to it would reach itself, so the payload leaves it out (`control::payload_address`) and the command writes a note on stderr that names the port and `--address`.
The client refuses a payload address whose host is unspecified, which an older daemon may have printed, as it refuses a payload without an address, and asks for `noetaxis daemon enroll --address <HOST>:<PORT>` with a host of the daemon's machine it reaches.
The protocol crate holds the payload's grammar, encoder and parser (`EnrollmentPayload`), so the daemon and the CLI share it without the CLI depending on the daemon.

`POST /v1/devices/enroll`, on the remote listener only, takes `{token, name}`.
The store checks the token in two phases (`Store::enroll_device`).
First a read transaction checks it: its digest must match the stored one in constant time, else `enrollment_token_invalid`; then it must be unused, else `enrollment_token_used`; then unexpired, else `enrollment_token_expired`.
That read takes no write lock, so a refused token is answered without waiting for, or holding up, a write of another connection.
Only a token that passed starts one `BEGIN IMMEDIATE` transaction, which checks it again with the same comparison and in the same order, then mints the device's ID, draws its secret, inserts the device with the secret's digest and marks the token used by that device, only where it is not used yet.
That transaction holds SQLite's write lock from its start, so of two enrollments with one token, in this process or another, exactly one enrolls a device, and a token used by another enrollment or expired between the two phases is refused by the second check.
A refusal writes nothing.
The answer holds the device's ID and secret, the only time the secret is shown.

Enrollment is not a keyed write.
A keyed write keeps its response to answer a retry ([ADR 0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md)), and that response would hold the raw secret in the store.
So a retry with the same token is refused with `enrollment_token_used`, and a device whose answer was lost enrolls again with a new token; the device the lost answer created shows in `noetaxisd device list`, and the owner revokes it.
The CLI's `noetaxis daemon enroll` creates its credential file, new and 0600, before it sends the token, so a path it cannot write never uses up a token.

### Routes without a credential

On the remote listener exactly two requests pass without a device credential: `POST /negotiate`, which changes nothing, and `POST /v1/devices/enroll`, whose credential is the token in its body (`transport::device`).
Every other request, the not-found fallback and the WebSocket upgrade included, needs a valid credential of an unrevoked device; the local token is never accepted there, and a device credential is never accepted on the local listener.

### Source credentials from a device

A source registration names a credential of one of three forms ([ADR 0021](0021-credentials-and-secret-storage.md)): `password`, which the client sends, and `env` and `file`, which make the daemon read one of its own environment variables or files each time it connects, and send the value as the PostgreSQL password, in clear when the server asks for it so.
On the remote listener that would let an enrolled device name a server it controls and receive the daemon's secrets: its TLS key, with which the device could impersonate the daemon to every other device even after its own revocation, its local token, or any variable of its environment.
So a source registration from the remote listener with an `env` or `file` credential is refused with `invalid_request`, before the idempotency key is looked up, before anything is read and before any connection is attempted.
The caller is a property of the connection, which the listener that accepted it sets (`service::sources::Caller`), not of the request, so no header or body can make a device a local client.
A device gives a password itself, with a `password` credential or in the URL, and a local client, which runs as the daemon's user, may still name the daemon's environment and files.
A source a local client registered with such a credential stays usable by every device, as the owner chose.

### Who may call the device operations

Issuing tokens is the administrative command `noetaxisd device token` only, which works on the state directory and so needs the owner's access to the daemon's machine.
Listing and revoking are `GET /v1/devices` and `POST /v1/devices/{device_id}/revoke` on the local listener only, with the local token, and the administrative commands `noetaxisd device list` and `noetaxisd device revoke <DEVICE_ID>`, which work on the store beside a running daemon.
An enrolled device can neither list, revoke nor enroll devices nor issue tokens: the remote router answers those paths with `not_found`.
Revoking takes no idempotency key: revoking a revoked device changes nothing and answers it with the time of its first revoke, which a trigger keeps.
Device writes belong to no workspace, so they record no event.

### How revocation reaches requests and streams

The device check reads the device from the store, on a blocking thread, for every request of the remote listener, so the next request of a revoked device is refused with `device_revoked`, whoever revoked it and with no cache to expire.

An event stream outlives the request that opened it, so the service keeps a revocation watch, a `tokio::sync::watch` channel of the revoked device IDs it knows (`service::devices`).
A revoke through the protocol adds the device as soon as its transaction commits; `Service::follow_revocations`, which runs beside the remote accept loop, reads the revoked devices from the store every `EXTERNAL_COMMIT_CHECK` (250 ms), the cadence at which the event stream already finds commits of other processes, so a revoke by `noetaxisd device revoke` beside the daemon reaches it within that interval.
Each event stream of the remote listener waits on the watch for its own device beside its events, and once the device is revoked closes with the close code 4005 and the reason `device_revoked`, before any event still queued for it.
So a revocation through the protocol closes the device's streams at once, and one by the command within 250 ms and the time a store read takes; streams of other devices and of local clients go on.
A request that passed the check before the revocation committed completes.

### Backup, export and another machine

A backup and an export carry the store copy, and with it the device rows with their secret digests and the enrollment tokens with theirs, never a raw secret or token.
They never carry the TLS key, the certificate, the local token or the address files: an export holds the store and the artifact files only ([ADR 0023](0023-artifact-storage-and-portable-export.md)).
A state directory restored from an export, on this machine or another, has no TLS identity until its first `device token` or `run --remote-listen` creates a new one with a new fingerprint.
So every device's pin fails against it, before any credential is sent, and its devices enroll again.
The restored device rows still hold their digests, so the owner revokes the rows of the devices that enrolled anew, or that should not follow, with `noetaxisd device revoke`.
To keep the devices' pins across a move, the owner copies `tls-key.pem` and `tls-certificate.pem` with owner-only modes, outside the export.

### Dependencies and `rust-version`

The workspace pins `rcgen` 0.14.12 with only `aws_lc_rs` and `pem`, so it brings no `ring` and no second rustls, and `tokio-rustls` 0.26.6 and `sha2` 0.11.3, which were already in `Cargo.lock` through the PostgreSQL driver; `rustls` 0.23.49 and `subtle` 2.6.1 were already pinned.
`Cargo.lock` keeps one `rustls`.
Their MSRVs are at most 1.88, so the workspace `rust-version` stays 1.89; [technology-evaluation.md](../architecture/technology-evaluation.md), "The remote access milestone", records the versions, licenses, MSRVs and what was verified.

## Trade-offs

A bearer secret over TLS is simpler than mutual TLS and revocable by a row in the store, at the cost that a secret copied from a device works from any machine until it is revoked; the threat model records this as not mitigated in Phase 4.
Pinning a self-signed certificate needs no certificate authority and no public name, at the cost that rotating the certificate needs every device to enroll again.
Reading the store on every remote request costs one indexed read per request, in exchange for revocation that takes effect on the next request with no cache and no restart.
Polling the store for revocations made beside the daemon bounds their reach to live streams by 250 ms, the same trade ADR 0020 made for events, instead of a file notification crate.
An unsalted SHA-256 is as strong as the 256 random bits it hashes, and costs microseconds where a password hash would cost milliseconds per request.
Not keying the enrollment loses the retry of a lost answer, in exchange for never storing a secret.

## Limitations

- Failed authentication is not rate limited and does not lock out; guessing a 256-bit secret or token is infeasible, but each try costs a handshake and a store read.
- There are no per-device or per-workspace permissions: an enrolled device can do everything a local client can, apart from the device operations.
- Device credentials do not expire; a device stays enrolled until it is revoked.
- The credential file on a device and the TLS key on the daemon's machine are protected by file modes alone.
- The enrollment payload carries its token in clear, so the channel that hands it over must be trusted until the token is used or expires.
- There is no tooling to rotate the certificate: removing `tls-key.pem` and `tls-certificate.pem` makes a new identity, and every device has to enroll again.
- A revoked device cannot be reinstated; it enrolls again as a new device.
- Only HTTP/1.1 is served; HTTP/2 and QUIC are not enabled.
- Tailscale, WireGuard and SSH tunnels are documented, not integrated.
- A device can still register as a source any file of a source kind the daemon's user can read outside the daemon's state directory.
  No source, whoever registers it, may resolve into the state directory, checked after canonicalization at registration and at each opening; a symbolic link retargeted by a local process between that check and the opening is the residual risk the threat model ("Credential theft") states.

## Reversibility

The scheme, the paths, the payload grammar and the file names are constants of `noetaxis_protocol::remote`, and the payload carries a version, so a later scheme, such as mutual TLS or a proof of possession, can be added beside this one within protocol version 1 and the old one retired by a new payload version.
The TLS configuration is built in one function, `transport::server_config`, and the client's in `daemon_remote::tls_config`, so a change of provider or protocol versions stays there.
The device rows and token rows are migration step 5 of the store, and a later schema change is a new step.
Moving the certificate to one from a certificate authority would replace the pinning verifier with a root store on the client and change no route.

## Evidence

Tests against a real `noetaxisd run --remote-listen` over real sockets, each on its own state directory under `CARGO_TARGET_TMPDIR` and ports the operating system chose, with a TLS client that pins the printed fingerprint (`crates/noetaxis-daemon/tests/daemon_support/remote.rs`), under `cargo test -p noetaxis-daemon`:

- `a_device_enrolls_over_tls_and_then_lists_attaches_and_follows_as_itself` (`tests/remote.rs`): enrollment with a fresh token over TLS, then listing workspaces, attaching and following events as the device.
- `a_used_an_expired_or_an_invalid_token_is_refused_with_its_code_and_enrolls_nothing` and `two_concurrent_enrollments_with_one_token_enroll_exactly_one_device` (`tests/remote.rs`).
- `every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade` (`tests/remote.rs`): no credential, the local token, an unknown device, a wrong secret and a revoked device, from 127.0.0.1, for requests and the upgrade, with no WebSocket opened.
- `plain_http_with_a_valid_credential_on_the_remote_port_gets_no_http_answer_and_changes_nothing` and `a_non_loopback_local_listen_is_refused_before_start_even_with_a_remote_listener` (`tests/remote.rs`).
- `the_fingerprint_and_a_device_credential_survive_a_restart_with_the_key_owner_only`, `stalled_connections_that_never_start_tls_hold_back_no_other_client`, `device_operations_are_split_between_the_listeners` and `a_daemon_without_a_remote_listener_prints_no_remote_line_and_removes_a_stale_address_file` (`tests/remote.rs`).
- `a_device_revoked_by_the_administrative_command_loses_its_stream_and_its_requests`, `a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests` and `a_revocation_made_without_a_remote_listener_holds_once_it_is_back` (`tests/remote_revocation.rs`): the close 4005 `device_revoked` within a bounded deadline, the next request and upgrade refused, another device's stream and a local stream still receiving events.
- `the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers` (`tests/remote_secrets.rs`): the store, its WAL before a checkpoint, every file of the state directory, the log at `trace`, events, a backup, an export and refusals.
- `a_device_registering_a_source_with_an_env_or_file_credential_is_refused_without_connecting` (`tests/remote.rs`): an `env` credential naming a variable of the daemon and `file` credentials naming its TLS key and local token, each for a PostgreSQL URL of a server the test controls, are refused with `invalid_request` and no connection reaches that server, a retry with the same key included; the device's own `password` credential and a local client's `env` credential do reach it.
- `a_local_client_cannot_register_a_source_that_resolves_into_the_state_directory` and `an_enrolled_device_cannot_register_a_source_that_resolves_into_the_state_directory` (`tests/remote.rs`): the store file, the store through a link outside, a `..` path, the state directory and its graph directory as `csv` directories, and a directory holding a `.csv` link into the state directory are refused with `invalid_request` for both callers, with no source and no event recorded.

The store and the administrative commands:

- `an_issued_token_enrolls_one_device_whose_secret_verifies`, `a_second_enrollment_with_one_token_is_refused_as_used_and_creates_no_device`, `an_expired_token_is_refused_and_creates_no_device`, `an_unknown_malformed_or_wrong_token_is_refused_as_invalid`, `a_blank_device_name_is_refused_without_using_the_token`, `an_enrollment_failed_at_its_last_moment_leaves_no_device_and_an_unused_token`, `two_concurrent_enrollments_with_one_token_enroll_exactly_one_device`, `refused_enrollments_are_answered_while_another_connection_holds_the_write_transaction`, `a_wrong_secret_and_an_unknown_or_malformed_id_are_refused_alike`, `a_revoke_keeps_its_first_time_and_a_revoked_device_is_told_apart_only_with_its_secret`, `revoking_an_unknown_device_is_refused_and_changes_nothing`, `the_devices_table_keeps_32_byte_digests_and_revocations` and `the_database_and_its_wal_hold_no_raw_token_or_secret` (`tests/store_devices.rs`).
- `a_version_4_store_with_data_is_migrated_to_version_5_with_its_data_intact` and `the_devices_table_keeps_a_secret_hash_and_never_the_secret` (`tests/store_migrations.rs`).
- `device_token_prints_one_payload_line_with_the_fingerprint_of_the_persisted_certificate`, `two_device_token_processes_on_a_fresh_state_directory_print_the_same_fingerprint`, `device_token_names_the_remote_address_when_its_file_exists`, `device_token_leaves_out_a_wildcard_remote_address_with_a_note`, `device_token_issues_the_token_for_its_ttl_and_refuses_zero_or_too_long`, `device_list_prints_one_line_per_device_without_a_secret_or_a_hash`, `device_revoke_prints_ok_keeps_the_first_time_and_refuses_an_unknown_device`, `device_subcommands_describe_themselves_in_help`, `a_certificate_without_its_key_is_an_error_and_a_lone_key_is_replaced`, `an_invalid_key_file_is_refused_without_quoting_it` and `the_identity_debug_form_shows_the_fingerprint_and_never_the_key` (`tests/devices_admin.rs`).

The client, under `cargo test --workspace`, which builds `noetaxisd` beside `noetaxis`, in `crates/noetaxis-cli/tests/daemon_remote.rs`:

- `an_enrolled_device_lists_attaches_snapshots_and_follows_as_a_local_client_does`, `enrollment_refuses_an_existing_file_a_used_or_expired_payload_and_another_certificate`, `a_revoked_device_has_its_follow_ended_and_its_next_command_refused`, `a_credential_file_with_another_fingerprint_fails_before_any_request`, `a_server_with_another_certificate_sees_no_completed_handshake_and_no_request` and `the_daemon_help_lists_enroll_and_the_device_option`.

Unit tests: `device_auth::tests::random_hex_is_256_fresh_bits_in_lowercase_hex`, `device_auth::tests::the_hash_is_sha256_of_the_text`, `device_auth::tests::only_the_stored_hash_matches`, `device_auth::tests::a_token_names_its_id_and_hides_its_text`, `device_auth::tests::a_device_secret_hides_its_text`, `tls_identity::tests::the_fingerprint_is_sha256_in_lowercase_hex`, `transport::device::tests::only_the_negotiation_and_the_enrollment_pass_without_a_credential`, `service::devices::tests::the_revocation_set_wakes_its_watchers_only_when_it_grows`, `control::tests::device_lines_print_as_documented`, `control::tests::token_lifetimes_parse_in_seconds_minutes_and_hours` and `control::tests::an_unspecified_remote_address_is_left_out_of_the_payload` in `crates/noetaxis-daemon/src`; `daemon_client::tests::enroll_needs_an_address_that_names_the_daemons_machine`, `daemon_remote::tests::the_verifier_accepts_exactly_the_certificate_with_the_pinned_fingerprint`, `daemon_remote::tests::the_verifier_refuses_a_fingerprint_of_the_wrong_length_or_case`, `daemon_remote::tests::the_verifier_reports_the_providers_schemes` and `daemon_remote::tests::a_credential_file_parses_and_its_debug_hides_the_secret` in `crates/noetaxis-cli/src`; and `remote::tests::enrollment_payloads_round_trip_with_and_without_an_address`, `remote::tests::malformed_enrollment_payloads_are_refused_without_quoting_them`, `remote::tests::device_credentials_round_trip_and_hide_the_secret`, `error::tests::device_codes_have_their_wire_names_and_differ_from_internal` and `event::tests::a_revoked_device_is_closed_with_its_own_private_close_code` in `crates/noetaxis-protocol/src`.
`crates/noetaxis-daemon/tests/threat_model.rs` checks that every test [the threat model](../security/threat-model.md) cites exists.

Each crate capability relied on, read in its source under `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`, is listed in "The remote access milestone" of [technology-evaluation.md](../architecture/technology-evaluation.md).
