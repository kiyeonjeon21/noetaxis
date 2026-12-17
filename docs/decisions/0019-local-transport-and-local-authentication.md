# ADR 0019: Local transport and local authentication

Status: Accepted (2026-12-17)

## Context

[ADR 0016](0016-daemon-crate-boundary-and-process-model.md) made `noetaxisd` a long-running daemon with its own crate and left the session protocol, its transport and its authentication to the protocol milestone.
[ADR 0017](0017-workspace-store-and-state-directory.md) gave the daemon an owner-only state directory, a lock that keeps one daemon on it, and a store that the daemon and the administrative commands share.
Until now the daemon took commands only as lines on its standard input, which only the process that started it can write.

This milestone lets a client on the same machine list, create, rename and close workspaces and sessions, attach and detach, and take snapshots, and the next decision record, ADR 0020, adds the event stream on the same listener.
So the daemon needs a listener that a local client can find, a wire for requests and responses and for a live stream, and a way to refuse every client that is not its owner's.
Remote access, with TLS, device enrollment and revocation, is a later milestone and is out of scope here.
[ADR 0025](0025-remote-transport-and-device-authentication.md) later decides it, with a second listener that speaks only TLS; the local listener stays as this record decides.

The wire types are those of the `noetaxis-protocol` crate, and [docs/protocol/v1.md](../protocol/v1.md) specifies them with examples.
This record states why the transport and the authentication are what they are; the code is `crates/noetaxis-daemon/src/transport.rs`, `src/transport/`, `src/local_auth.rs` and `src/service.rs`.

## Alternatives

### Listener

- **A Unix domain socket in the state directory.**
  File permissions would be the access control, and no port would be taken.
  A socket path must fit `sun_path`, 104 bytes on macOS (`libc` 0.2.191, `src/unix/bsd/mod.rs` line 150) and 108 on Linux (`src/unix/linux_like/mod.rs` line 211).
  A state directory under a user's home with a long name, and every per-test state directory under `CARGO_TARGET_TMPDIR`, does not fit: the test state directories of this checkout put the socket at 138 bytes.
  Binding through a shorter symlink or a relative path would work around it at the cost of a second path rule every client has to follow.
  Rejected.
- **A TCP listener on every interface, with the token as the only guard.**
  It would expose the daemon to the network before remote mode has TLS and enrollment.
  Rejected.
- **A TCP listener on a loopback address, with a port the operating system chooses.**
  Stock HTTP and WebSocket clients connect to it, any state directory path works, and parallel tests and daemons never collide on a port.
  This is the chosen option.

### Wire

- **A custom framed protocol over the socket.**
  Every client would need its own framing, and the event stream would need its own flow control.
  Rejected; the master prompt rules out a custom transport.
- **gRPC.**
  It would add code generation and an HTTP/2 stack for a handful of JSON-shaped messages.
  Rejected.
- **HTTP/1.1 with JSON bodies for requests and responses, and a WebSocket per followed workspace for the event stream.**
  Both are spoken by every platform's standard client, and one listener carries both.
  This is the chosen option.

### Local authentication

- **None, relying on the loopback address.**
  Any process of any user on the machine could connect.
  Rejected.
- **Peer credentials of the connection (`SO_PEERCRED`, `getpeereid`).**
  They exist only for Unix domain sockets, which the listener is not.
  Rejected with the Unix socket.
- **A random token in an owner-only file of the state directory, sent as a bearer token.**
  Reading the file needs the owner's access to the 0700 state directory, so holding the token proves it.
  This is the chosen option.

### HTTP server crates

- **hyper alone.**
  It would mean writing routing, path parameters, JSON extraction and the WebSocket upgrade by hand.
  Rejected.
- **axum on hyper, with tokio-tungstenite for the WebSocket.**
  It is the router over hyper that the Tokio project maintains, its WebSocket support is tokio-tungstenite, and it adds no runtime beside the Tokio the daemon already has.
  This is the chosen option.

## Choice

### The listener

`noetaxisd run --listen <ADDR>` listens on `ADDR`, by default `127.0.0.1:0`, where port 0 lets the operating system choose a free port.
An address that is not a loopback address, such as `0.0.0.0:0` or `[::]:0`, is refused with one error line and exit status 1 before the state directory is created or locked (`transport::check_loopback`).

`run` locks the state directory and opens the store as before, then builds a multi-threaded Tokio runtime, spawns the listener task on it, and waits on a `tokio::sync::oneshot` channel, with `blocking_recv` on the main thread, for the bound address or the bind error.
No `block_on` runs in the daemon.
Once the address is known, the daemon writes the address and token files ("Discovery") and only then prints its readiness line on stdout:

```text
noetaxisd ready listen=127.0.0.1:49731 state-dir=/Users/me/Library/Application Support/noetaxis
```

The state directory is last, so a path with spaces is the rest of the line.
A client or a test that starts the daemon reads the address from this line; any other client reads it from the address file.

### Connections

The accept loop serves each connection as HTTP/1.1 with upgrades, through one axum router whose state is per connection: the transport-free `Service` and the connection's `ClientConnection`.
The `ClientConnection` is dropped when the connection ends, which releases every session the connection attached to, so attach and detach are presence of one connection, kept in memory and never written to the store.
Transport code stays in `src/transport.rs` and `src/transport/`: the words axum, hyper and tungstenite appear nowhere else in `crates/noetaxis-daemon/src`, and the service and the store know no HTTP or WebSocket type.
Every store call of the service runs on a blocking thread through `tokio::task::spawn_blocking`.

### Discovery

Once the listener is bound, the daemon writes two files in its state directory, each mode 0600 like every file there, each written in full to a staged file and renamed into place so a client never reads half of one:

| File | Content | Constant |
| --- | --- | --- |
| `listen-address` | `host:port` and a line ending | `noetaxis_protocol::local::ADDRESS_FILE` |
| `local-token` | the token in lowercase hexadecimal and a line ending | `noetaxis_protocol::local::TOKEN_FILE` |

The file names, the header names, the bearer scheme and the paths are constants of `noetaxis_protocol::local`, so the daemon and every client share one discovery contract and no client depends on `noetaxis-daemon`.
A client resolves the state directory the way `noetaxisd` does (the `--state-dir` flag, else `NOETAXIS_STATE_DIR`, else the platform default of ADR 0017), reads both files and connects to `http://<address>` and `ws://<address>`.

### The local token

Each `noetaxisd run` draws a new token of 32 bytes, 256 bits, from the operating system's generator through `getrandom` (`LocalToken::mint`).
A daemon that restarts has a new token, so a client rereads both files when it reconnects.
Every request carries `Authorization: Bearer <token>`, the negotiation and the WebSocket upgrade of the event stream included.
A middleware layered over the whole router, its fallback and its method fallback included, checks the header before any route runs; a missing header, another scheme or a token that is not the daemon's is answered with status 401, `WWW-Authenticate: Bearer` and the structured `unauthenticated` error, and nothing else happens: no route runs and no WebSocket opens.
The daemon compares tokens with `subtle`'s constant-time slice comparison, which returns early only when the lengths differ, and the length of a valid token is public anyway.

The token type has no `Display` and a redacting `Debug`, so it cannot reach stdout, stderr, a log line, an event or an error by formatting; the token file is the only place it is written.
No response echoes a presented token either.

### Protocol behavior on the HTTP side

`POST /negotiate` chooses the highest version both offered and supported, version 1 today, or refuses with `unsupported_version` and the supported versions.
A mutating request without a valid `Idempotency-Key` header is refused with `missing_idempotency_key` before its body is parsed.
A body that is not the expected JSON is `invalid_request`, and a path or a method version 1 does not define is `not_found`, so every refusal is a structured error with the status of its code.
How idempotency keys are fingerprinted, stored and retained is ADR 0020's decision, on the keyed store writes of this milestone.

### The client command group

The minimal client is the `noetaxis daemon` group of subcommands of the existing `noetaxis` binary, as ADR 0016 decided.
It finds the daemon through the two files of the state directory, depends on `noetaxis-protocol` and a client transport, and never on `noetaxis-daemon`.

## Trade-offs

A loopback port is reachable by every local user, unlike a Unix socket in a 0700 directory; the token, not the address, is what keeps them out, so the token's secrecy carries the whole access control.
HTTP and WebSocket cost a header parse per request and the size of the axum, hyper and tungstenite dependency tree, in exchange for stock clients on every platform and no framing of our own.
Serving connections with an accept loop of our own instead of `axum::serve` costs about twenty lines, in exchange for a per-connection state whose drop releases the connection's presence exactly when the connection ends.
A new token per run means a long-lived client must reread the token after a daemon restart, which it must do for the address anyway.

## Limitations

- Any process running as the owner of the state directory can read the token and act as a client; local authentication separates users, not processes of one user.
- The token stays valid for the whole run; it is not rotated while the daemon runs.
- The address and token files of a daemon that stopped stay in place until the next run replaces them, so a client can find a stale address and has to handle a refused connection.
- Only HTTP/1.1 is served; HTTP/2 is not enabled.
- No TLS: remote mode, with certificates, enrollment and revocation, is a later milestone.
  It is the remote listener of [ADR 0025](0025-remote-transport-and-device-authentication.md), which the local listener's token is not accepted on.

## Reversibility

The listener, the files and the bearer scheme are named only through `noetaxis_protocol::local`, so moving to a Unix socket later, for example where the path fits, is a change of that module, of the accept loop and of the client connector, with the files as the discovery point either way.
Replacing axum is confined to `src/transport/`, since the service takes and returns protocol types.
The token format can change at any run, since each run draws a new one and no token is stored beyond the run.

## Evidence

Tests against a real `noetaxisd` process over real sockets, each on its own state directory under `CARGO_TARGET_TMPDIR` and its own ephemeral port, with readiness instead of sleeps, in `crates/noetaxis-daemon/tests/protocol.rs` with the harness `tests/daemon_support/mod.rs`:

- `the_readiness_line_names_a_loopback_address_that_accepts_protocol_connections`: the readiness line, the 0600 address and token files, a 256-bit hexadecimal token, and requests answered on the printed address.
- `negotiation_chooses_version_1_from_an_offer_that_includes_it` and `negotiation_refuses_an_offer_of_only_unsupported_versions_with_the_supported_ones`.
- `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it`: every route, a mutation with its key included, and the WebSocket upgrade of the event stream, without a token, with a wrong, truncated or extended token, with another scheme and without a scheme, are refused with 401 and `unauthenticated` and change nothing; the same requests with the token succeed.
- `workspaces_and_sessions_made_over_the_protocol_match_what_the_store_holds`: list, create, rename and close agree with `noetaxisd workspace show`, `workspace list` and `session list`, and refused requests change nothing.
- `attach_and_detach_leave_every_session_and_event_unchanged_even_when_a_connection_drops`.
- `a_key_retried_on_the_same_connection_answers_the_first_response_and_changes_once`, `a_key_retried_on_a_new_connection_answers_the_first_response_and_changes_once`, `a_key_retried_after_the_daemon_restarts_answers_the_first_response_and_changes_once`, `a_mutating_request_without_a_valid_idempotency_key_is_refused_and_changes_nothing` and `a_key_reused_for_another_request_is_refused_and_changes_nothing`.
- `a_snapshot_answers_the_state_with_the_sequence_number_it_reflects`.
- `run_refuses_a_non_loopback_listen_address_before_it_touches_the_state_directory`.
- `the_local_token_appears_in_no_output_and_no_response_body`.

In `crates/noetaxis-daemon/tests/process.rs`, `readiness_comes_only_after_the_store_is_migrated_and_locked` parses the extended readiness line, and `state_files_are_owner_only_under_a_permissive_umask` checks that the address and token files are 0600 under umask 000.
Unit tests: `local_auth::tests::a_minted_token_is_256_random_bits_in_lowercase_hex`, `local_auth::tests::only_the_same_token_verifies`, `local_auth::tests::the_debug_form_hides_the_token`, `transport::tests::only_loopback_addresses_are_accepted`, `service::tests::presence_is_released_by_detach_and_by_a_dropped_connection`, `service::tests::store_errors_map_to_their_protocol_codes`, `service::tests::canonical_json_sorts_keys_at_every_depth_and_drops_whitespace`, `service::tests::the_advanced_signal_only_rises_and_wakes_its_watchers_when_it_does` and `control::tests::acks_and_records_print_as_documented`.
All of these pass under `cargo test -p noetaxis-daemon`.

Crates added to `[workspace.dependencies]` by this decision, with the capability each is relied on for, read in its source under `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`; every MSRV is at most the workspace's 1.89:

| Crate | Version | License | MSRV | Used by |
| --- | --- | --- | --- | --- |
| `axum` | 0.8.9 | MIT | 1.80 | daemon, features `http1`, `json`, `tokio`, `ws` |
| `hyper` | 1.13.1 | MIT | 1.63 | daemon (`server`, `http1`); daemon tests (`client`, `http1`) |
| `hyper-util` | 0.1.22 | MIT | 1.85 | daemon (`tokio`, `service`); daemon tests (`tokio`) |
| `http-body-util` | 0.1.5 | MIT | 1.61 | daemon tests |
| `subtle` | 2.6.1 | BSD-3-Clause | not declared, edition 2018 | daemon |
| `tokio-tungstenite` | 0.29.0 | MIT | 1.63 | daemon tests (`handshake`); the daemon through axum's `ws` |

`tungstenite` 0.29.0 (MIT OR Apache-2.0, MSRV 1.71) comes in with `tokio-tungstenite` and is not pinned on its own.

- An axum router serves as a plain Tower service on any request body: `impl<B> Service<Request<B>> for Router<()>` in `axum-0.8.9/src/routing/mod.rs` line 569, made per connection with `Router::with_state` at line 408.
- `Router::layer` wraps the routes, the fallback router and the catch-all fallback alike (`axum-0.8.9/src/routing/mod.rs` lines 303 to 315), so the token check runs before every route and before the not-found answer; `method_not_allowed_fallback` (line 374) answers a wrong method with `not_found`.
- axum serves a Tokio `TcpListener` by wrapping the stream in `TokioIo`, the router in `TowerToHyperService`, and calling `serve_connection_with_upgrades` (`axum-0.8.9/src/serve/mod.rs` lines 367 to 396, the `Listener` for `TcpListener` in `src/serve/listener.rs` line 26); the daemon's accept loop does the same with hyper's HTTP/1.1 `serve_connection` (`hyper-1.13.1/src/server/conn/http1.rs` line 470) and `with_upgrades` (line 201), `TowerToHyperService` (`hyper-util-0.1.22/src/service/glue.rs` line 19) and `TokioIo` (`hyper-util-0.1.22/src/rt/tokio.rs` line 78).
- The WebSocket upgrade is an extractor that reads the handshake headers from the request parts and takes hyper's `OnUpgrade` from its extensions (`axum-0.8.9/src/extract/ws.rs` lines 449 and 495), so a middleware that reads the `Authorization` header runs, and can refuse, before any upgrade; the switch is answered with status 101 (line 388), and close frames carry a code and a reason (`CloseFrame` at line 741, the standard codes from line 1031).
- A WebSocket client handshake runs on any stream with any request (`tokio-tungstenite-0.29.0/src/lib.rs` line 81), the request being a plain `http::Request` with custom headers (`impl IntoClientRequest for Request`, `tungstenite-0.29.0/src/client.rs` line 262); an answer other than 101 is `Error::Http` with the response (`tungstenite-0.29.0/src/handshake/client.rs` line 223, `src/error.rs` line 71).
  `requests_and_upgrades_without_a_valid_local_token_are_refused_and_succeed_with_it` exercises it.
- The test client keeps one HTTP/1.1 connection across requests with hyper's client connection (`handshake` at `hyper-1.13.1/src/client/conn/http1.rs` line 150, `ready` at line 175, `send_request` at line 230) and reads bodies with `BodyExt::collect` (`http-body-util-0.1.5/src/lib.rs` line 103).
- `subtle`'s `ConstantTimeEq for [T]` (`subtle-2.6.1/src/lib.rs` line 289) compares two slices in time independent of their content and returns early only when their lengths differ.
- Tokio's `watch::Sender::send_if_modified` (`tokio-1.54.2/src/sync/watch.rs` line 1189) changes the value also when no receiver exists, so the service's per-workspace advanced signal keeps the latest sequence number before anyone watches it.
