# ADR 0021: Credentials and secret storage

Status: Accepted (2026-12-17)

## Context

The source registry milestone lets a client register a data source in a workspace of `noetaxisd` and discover it later, possibly after the daemon restarted.
A PostgreSQL source usually needs a password, and the daemon has to connect again for every discovery without the client sending the password again.
So the daemon has to keep the password somewhere, or know where to find it, for as long as the source exists.

Until now no daemon state held a credential.
The workspace store of [ADR 0017](0017-workspace-store-and-state-directory.md) is a SQLite database in WAL mode, copied whole by `noetaxisd backup`, and its events are replayed to every client of the workspace ([ADR 0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md)).
A password written to the store would be in its WAL, its backups and possibly its events, and could not be taken back out of a backup already made.
The core already keeps a password out of its own outputs: `Secret` redacts in `Debug` and `Serialize`, and `PostgresConnector::from_url_with_env` splits a URL into a password-free location and a `Secret` ([ADR 0009](0009-postgresql-connector.md)).
The CLI also reads `PGPASSWORD` from its own environment; a long-running daemon serving several sources cannot treat one process-wide variable as every source's password.

[master-prompt.md](../master-prompt.md), section 21, "Database credentials", asks to store credentials on the execution host in secure storage, such as the macOS Keychain, an OS credential store or a user-configured secret manager, and never as plain text in workspace files, Git repositories, logs, protocol events or analytical artifacts.
macOS has the Keychain; a Linux host without a desktop session usually has no Secret Service, and CI runs on such a host.

This record decides where a source's password lives, what the store and every other surface keep instead, how a password given inline is handled, and what a backup, a restore and a removal mean for it.
The code is `crates/noetaxis-daemon/src/secret.rs`, `src/secret/file.rs`, `src/secret/keychain.rs`, `src/service/sources.rs` and `src/logging.rs`; the wire form is in "Sources" of [docs/protocol/v1.md](../protocol/v1.md).

## Alternatives

### What the store keeps

- **The password, encrypted with a key of the daemon.**
  The key would have to live somewhere the daemon reads without a user, which is the same problem one level down, and every backup would carry the ciphertext.
  Rejected.
- **The password in plain text.**
  It would reach the WAL, every backup and every copy of the state directory.
  Rejected.
- **A reference to where the password is, never the password.**
  The store, its WAL and its backups hold nothing secret, whatever happens to them.
  This is the chosen option.

### Where a password the daemon is given lives

- **The OS credential store through the `keyring` crate, on every platform.**
  It would bring in the Linux Secret Service and the Windows credential store, which are non-goals of this milestone, and a Linux host without a desktop session still would not have one.
  Rejected for this milestone; [technology-evaluation.md](../architecture/technology-evaluation.md), "The source registry milestone", records the reason.
- **The macOS Keychain through `security-framework`, and owner-only files in the state directory elsewhere.**
  The Keychain encrypts the item at rest and is the platform's own credential store; the file backend works on any Unix host and in CI, at the cost of a password protected by file permissions alone.
  This is the chosen option.

### A password inside a PostgreSQL URL

- **Refuse the registration, and ask for a reference.**
  It is the safest for the daemon, but a user who pastes a working URL gets an error, and the URL as sent is already in the request either way.
  Rejected.
- **Accept it and move the password to the secret backend before anything else sees it.**
  The URL a user pastes works, and what the daemon keeps is the same as for a `password` credential.
  This is the chosen option.

### The daemon's own `PGPASSWORD`

- **Use it as the CLI does, when a source names no credential.**
  Every source without a credential would connect with the same password, which depends on how the daemon was started, not on the source.
  Rejected.
- **Never read it.**
  A source connects only with what its own reference names.
  This is the chosen option.

## Choice

### References

What the daemon writes anywhere is a `SecretRef`, never a value.
Its JSON form, tagged by `type`, is the `credential` column of the store's `sources` table (migration step 3):

- `{"type":"env","name":"..."}`: an environment variable of the daemon, read each time the source opens.
  The name must be a portable one: an ASCII letter or `_`, then ASCII letters, digits or `_`.
- `{"type":"file","path":"..."}`: the absolute path of a regular file that grants no access to its group or others (mode 0600 or narrower), read each time the source opens.
  The file is checked before it is opened, so a FIFO is never opened, and again through the open handle, so a file swapped in between is refused; one line ending at its end is not part of the password.
- `{"type":"stored","backend":"keychain"|"file","item_id":"pw_..."}`: an item the daemon stored in a secret backend, under an item ID of its own, `pw_` and a fresh minted body, which is not the source ID.

Only a PostgreSQL source takes a credential; any other kind with one is refused with `invalid_request`.
On the wire, a source's `credential` shows the `env` name, the `file` path, or only the backend of a `stored` item: the item ID stays in the daemon.

### The credential of a registration

A registration names its password in one of three ways (`SourceCredential` in the protocol):

- `env` or `file`, kept as given.
  The daemon resolves it once at registration to open the source, and again at every discovery.
- `password`, with the value: the daemon opens the source with it, then stores it in the selected backend and keeps the `stored` reference.
- A password inside the URL, in its user information or as a `password` parameter: the inline-password rule below.

### The inline-password rule

A `postgres` registration is split by the core's `PostgresConnector::from_url_with_env` before anything else happens to it: before the idempotency key is looked up, before the fingerprint is made, before any log record, store call or event.
The password becomes a `password` credential and the location becomes the URL without it; from then on the request is handled exactly as one that sent the password-free URL with a `password` credential.
The password is registered with the log's redactor at once, in its plain and percent-encoded forms.

So a password given inline is never stored, fingerprinted, logged or echoed:

- the store row, the idempotency key's fingerprint and its stored response hold the password-free location, and the fingerprint names the credential only as `{"type":"password"}`;
- no response, event, error or log line holds the URL as given;
- the `source.registered` event carries the source's name and kind only.

A request with both a password in its URL and a `credential` is refused with `invalid_request`, and so is an empty `password` value.
The client's own registration request is the only protocol message that ever carries the password; a client that can name a reference sends that instead, and `noetaxis daemon source register` offers `--password-env` and `--password-file` for it.

### Registration order and failures

A registration is checked, then its key looked up, then its workspace and name checked, then its credential resolved and the source opened read-only, and only then is a supplied password stored in the backend and the source committed with its event in one keyed store write.
A registration refused at any step stores no source, no event and no key.
When the keyed write fails, or answers an earlier write of the same key, the password stored for this call is deleted again, so a refused registration keeps no secret either.

### Backends and their selection

`SecretBackend` is a trait of the daemon with `store`, `read` and `delete`, and two implementations:

- **`keychain`**, macOS only and the default there: a generic password of the user's default Keychain, with the service name `noetaxisd` and the item ID as its account, through `security-framework`'s generic password functions.
  The Keychain encrypts it at rest.
- **`file`**, the default on every other platform: one file per item, named by its item ID, in the directory `secrets/` of the state directory.
  The directory is created 0700 and each item 0600 with `create_new`, so an existing item is never overwritten, and reading an item refuses a file that is no longer owner-only.

`noetaxisd run --secret-backend <keychain|file>` selects the backend, else the `NOETAXIS_SECRET_BACKEND` environment variable, else the platform default; the flag wins.
An unknown name is a usage error for the flag and one `error:` line for the variable, and `keychain` on a platform other than macOS stops `run` at startup with one `error:` line, before the listener is bound.
Opening the Keychain backend does not touch the Keychain.
The selected backend is logged at `info` as `secret backend selected`.
Only `run` opens a backend; the administrative commands never read a secret.

### Weaker options, and why

The Keychain is the only backend that encrypts a password at rest.
The other two places a password can be are weaker, and are labeled so in `noetaxisd run --help`, the module documentation and here:

- **The `file` backend and a `file` reference** keep the password in plain text at rest, protected by the file mode alone.
  Anyone who can read the file as its owner, or as root, reads the password, and so does anything that copies the state directory or the referenced file, such as a home directory backup.
- **An `env` reference** keeps the password in the daemon's environment for the daemon's whole life.
  It is inherited by every child process the daemon or the shell that started it spawns, and it is visible to the owner of the process and to root through the operating system's process inspection.

They exist because a Linux host without a Secret Service, CI among them, has no OS credential store to use, and because an operator may already keep a password in a file or a variable that a deployment tool manages.

### The daemon's environment and `PGPASSWORD`

A PostgreSQL source opens with `PostgresConnector::from_config_with_env` and an environment that holds nothing, and a registration's URL is split with `from_url_with_env` and the same empty environment.
So the daemon never connects with its own `PGPASSWORD`, or any other variable a source's reference does not name; a source registered without a credential connects only when the server wants no password.

### Redaction

Every value the daemon resolves or stores, and the local token, is registered with the redactor of the log, whose module documentation in `src/logging.rs` is the specification of the log.
Each log line is redacted before it is written: every registered value, plain and percent-encoded with upper and lower case hexadecimal, and the user information of every URL, become `[REDACTED]`.
Redaction is the last line of defense; no code logs a password on purpose, and errors name a variable by its name and a file by its path, never by its content.

### Removal

Removing a source commits its removal and its `source.removed` event first, then deletes the item of a `stored` reference from its backend.
A variable or a file the source referenced is left as it is: the daemon did not create it.
A failed delete is logged as a warning, and the removal still stands.
A crash between the commit and the delete leaves an item no source refers to; when the daemon starts, it deletes every `pw_` item file of the file backend that no source of the store refers to.
Items of the Keychain cannot be listed through the backend, so such a leftover Keychain item stays there.

### Backups and restoring

`noetaxisd backup <DEST>` copies the store database only ([ADR 0017](0017-workspace-store-and-state-directory.md)).
A backup therefore holds references and no password: not the content of the `secrets/` directory, not the Keychain's items, not the referenced variables or files.

Restoring a backup restores the references.
A source with an `env` or `file` reference connects again when the variable or the file is there for the restored daemon.
A source with a `stored` reference connects again only when the same backend still holds its item: the same user's Keychain on the same machine, or the same `secrets/` directory, copied beside the store when the state directory is moved.
Otherwise its discovery is refused with `secret_unavailable`, and the source has to be removed and registered again with its password; editing a source or rotating its secret through the protocol is not offered yet.
A daemon started on a restored store also deletes, as above, the file backend's items that the restored store does not refer to.

## Trade-offs

A reference costs a read of the variable, the file or the backend on every discovery, and a registration that names a reference depends on that reference staying valid; in exchange, the store, its WAL, its backups and every event are free of secrets whatever happens to them.
Accepting an inline password costs the daemon one more input to handle with care, in exchange for a URL that works as pasted; the request itself carries the password either way.
The file backend makes the daemon work on every Unix host and in CI at the cost of a password in plain text protected by the file mode; the Keychain protects it better, but only on macOS.
That falls short of the secure storage section 21 of the master prompt asks for, which is why it is labeled weaker and is never the default where the Keychain exists; it still keeps the password out of the workspace store, its backups, logs, events and artifacts.
Never reading `PGPASSWORD` costs a user who relied on it in the CLI one flag, `--password-env PGPASSWORD`, in exchange for every source connecting only with what it names.

## Limitations

- The file backend and the `env` and `file` references keep the password in plain text at rest or in memory, as described above.
- No Linux Secret Service and no Windows credential store backend exists; on Linux the file backend replaces them.
- A leftover Keychain item, from a crash between a removal's commit and the item's delete, stays in the Keychain.
- A source stored in one backend cannot be read by a daemon running another backend: switching backends makes the `stored` references of the other one fail with `secret_unavailable`.
- The fingerprint names a `password` credential by its type only, so a retry with the same key and another password is answered with the first response.
- A secret cannot be rotated and a source cannot be edited through the protocol; removal and registration again is the way.
- The Keychain test stores, reads and deletes an item through the backend; whether the Keychain asks the user when another build of `noetaxisd` reads an item an earlier build stored, and how it behaves while the login Keychain is locked, is not verified here.
- Redaction finds a registered value in its plain and percent-encoded forms only; a value transformed in another way, such as base64, would not be found, which is why no code logs a value at all.

## Reversibility

A reference is JSON text tagged by `type`, so a new backend, such as the Linux Secret Service, is a new `BackendKind`, a new implementation of `SecretBackend` and a new name for `--secret-backend`, with no migration step: existing references keep their backend.
Refusing inline passwords instead would be a change of `Service::check` in `src/service/sources.rs` and of the protocol document, and would leave existing sources as they are.
Changing the platform default is a change of `BackendKind::platform_default`, which affects only passwords stored afterwards.

## Evidence

Tests of this decision, each against a real `noetaxisd run` over real sockets on its own state directory under `CARGO_TARGET_TMPDIR`, unless noted.
The daemon test harness `tests/daemon_support/mod.rs` starts every daemon with `NOETAXIS_SECRET_BACKEND=file`, so no test of the default run touches an OS keyring.
The PostgreSQL tests are in `crates/noetaxis-daemon/tests/sources_postgres.rs` and follow the fixture rule: they skip without `NOETAXIS_TEST_POSTGRES_URL` and fail when `CI` is set without it.
Its marker is the real password of the fixture role `noetaxis_reader`, which holds an at sign, a slash, a colon, a percent sign and a space, searched plain and percent-encoded in upper and lower case hexadecimal, and each test first shows its scanner finding a planted marker.

The inline password (AC-4):

- `an_inline_password_is_moved_to_the_secret_backend_and_never_stored_as_given`: sources registered with the password in the URL's user information and in its `password` parameter keep the password-free location and a `stored` reference to the file backend, and discover with the password the backend now holds; a registration with a wrong inline password is refused with `source_unavailable` and changes no source, sequence number or secret.
  The raw bytes of `store.sqlite3`, its `-wal` file and its `-shm` file hold neither password form nor any URL as given; each `sources` row holds the password-free location and a reference to a `pw_` item whose file holds the password; the stored idempotency responses hold the password-free location and the refused key is not stored.
  The log at the most verbose level, stdout and every message the daemon sent hold no password, and the client's own registration requests are the only messages that do.

The marker on every surface (AC-5):

- `the_marker_reaches_no_surface_at_the_default_log_level` and `the_marker_reaches_no_surface_at_the_most_verbose_log_level` run one scenario at the default level and at `trace`: sources registered by `env` reference, by `file` reference and with the password inline, three refused registrations, show, list, discovery, `noetaxisd backup`, a restart that discovers every source again without being given any password, and a replay of every event.
  The marker is in none of: the store, its `-wal` and `-shm` files, every graph file and every other file of the state directory but the file backend's own items, every event of the workspace with its payload, the whole stdout and stderr of both runs, the stdout and stderr of `noetaxisd backup` and `noetaxisd workspace show`, the backup file, and every captured protocol message in both directions, HTTP request and response bodies and WebSocket frames, apart from the client's own two registration requests that sent it inline.
  The capture, the event list and, at `trace`, the log are asserted non-empty, and the log is asserted to hold the backend selection, the registrations, the refusals with their codes and the discoveries; at the default level stderr is empty.

Refusals and the empty environment:

- `a_postgres_source_without_a_password_it_can_read_is_refused_and_changes_nothing`: a source without a credential, on a server that wants a password, is refused with `source_unavailable`, and an `env` reference to an unset variable with `secret_unavailable`, with no source, event or secret left.
  It does not set `PGPASSWORD` on the daemon; the empty environment is in `Target::with_connection` and `Service::check` of `src/service/sources.rs`.
- `a_postgres_source_registers_by_env_reference_with_one_event_on_the_stream_and_in_replay`.
- In `crates/noetaxis-daemon/tests/sources.rs`, `refused_registrations_leave_no_source_no_event_and_no_secret` and `a_starting_daemon_deletes_the_graph_files_and_stored_secrets_of_sources_that_are_gone`.

The backends and their selection (AC-6):

- `crates/noetaxis-daemon/tests/secret_file.rs`, in process: `an_item_is_an_owner_only_file_that_reads_back_and_is_gone_after_delete`, `opening_again_keeps_the_items_and_narrows_the_directory_mode`, `an_existing_item_is_never_overwritten`, `an_item_that_is_no_longer_owner_only_is_refused_by_path`, `invalid_item_ids_and_other_backends_references_are_refused`, `a_file_reference_resolves_without_its_final_line_ending_and_is_registered` and `a_file_reference_that_is_open_not_regular_relative_or_empty_is_refused_by_path`.
- `crates/noetaxis-daemon/tests/logging.rs`: `the_file_backend_creates_an_owner_only_secrets_directory`, `a_wrong_level_or_backend_in_the_environment_is_one_error_line`, `a_wrong_level_or_backend_flag_is_a_usage_error`, `the_run_help_documents_the_level_and_the_backend`, and, by platform, `the_keychain_backend_off_macos_fails_at_startup_with_one_error_line` or `the_keychain_backend_on_macos_is_selected_without_touching_the_keychain`.
- Unit tests: `secret::tests::backend_names_parse_and_the_platform_default_follows_the_os`, `secret::tests::references_serialize_tagged_and_without_a_value`, `secret::tests::the_resolver_delegates_stored_items_and_registers_their_values`, `secret::tests::a_missing_empty_or_non_utf8_variable_is_refused_by_name_only`, `service::sources::tests::stored_references_lose_their_item_id_on_the_wire`, and the redaction tests `logging::tests::a_registered_value_is_redacted_percent_encoded_in_either_case` and `logging::tests::the_userinfo_of_every_url_is_redacted`.
- The Keychain backend: `an_item_is_stored_read_back_and_deleted` in `crates/noetaxis-daemon/tests/secret_keychain.rs`, compiled on macOS only and `#[ignore]`d, stores, replaces, reads back and deletes a uniquely named item of the real Keychain.
  It is excluded from the default run and is run locally on macOS with:

  ```sh
  cargo test -p noetaxis-daemon --test secret_keychain -- --ignored
  ```

  It was run locally on a macOS 26 host on 2026-12-17; it does not run in CI, whose hosts are Linux.

All but the Keychain test run under `bash scripts/postgres-fixture.sh run cargo test -p noetaxis-daemon`, and in the workspace `Test` step of the `rust` CI job.

This decision adds `security-framework` 3.7.0, on macOS only; its version, license, MSRV and the functions relied on, read in its source, are in [technology-evaluation.md](../architecture/technology-evaluation.md), "The source registry milestone: logging and secret storage".
