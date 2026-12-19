# ADR 0040: Persistent terminal blocks

Status: Accepted (2026-12-19), amends 0028

## Context

Phase 5 asks for persistent PTY sessions ([master-prompt.md](../master-prompt.md) section 27): the execution host owns the terminal process, the process keeps running when no client is attached, clients render the terminal state and send authorized input, and the terminal supports resize and reconnection.
[ADR 0028](0028-pty-host-and-terminal-emulation.md) built the daemon's module `terminal`, a PTY host with libghostty-vt terminal emulation, and left it unused: replies of the terminal were dropped, nothing was persisted, and no protocol operation reached it.
[ADR 0039](0039-policy-and-approvals.md) stored and decided a per-device terminal input grant and left enforcing it to this milestone.

This milestone turns the module into Terminal blocks of session protocol version 1.
A client creates a terminal in a session; `noetaxisd` owns its PTY and its process; every attached client gets the same output bytes; a client that attaches later gets the exact current screen with the output position it reflects; the history is bounded; a restart of the daemon records every running terminal `interrupted` and starts nothing, as [ADR 0024](0024-execution-states-recovery-and-shutdown.md) decided for queries.

What the system already has, before this decision:

- `TerminalHost`, `PtyProcess`, `Emulator`, `Snapshot` and `Screen` of the module `terminal`, with the libghostty-vt snapshot as an opaque byte format that "may change in any release" (ADR 0028, "Snapshots");
- the workspace store, whose `blocks` table admits the block types `sql` and `table` only, by a `CHECK` of migration step 1 that cannot be widened under `foreign_keys=ON`, as the comment of step 8 records for `minted_ids`;
- the event stream of a workspace with its bounded per-client queue, its slow consumer close and its device revocation watch ([ADR 0020](0020-event-stream-snapshot-replay-idempotency-and-retention.md), [ADR 0025](0025-remote-transport-and-device-authentication.md));
- `ApprovalPolicy::decide` with `ActionKind::TerminalInput` and `Device::holds_terminal_input`, enforced by no request.

This record decides the transport and its sequence rule, the wire form of a snapshot, how often a screen is persisted, input arbitration, resize precedence, the scrollback caps, the environment of the process, restart behavior and how the protocol changes.

## Alternatives

### The output sequence

- **The event sequence of the workspace, one event per output chunk.**
  Rejected: output would enter the store, every keystroke's echo would be a write, and retention would drop history by event count instead of by bytes.
- **A chunk counter per terminal.**
  Rejected: a chunk's size depends on the reads of one daemon, so two snapshots could not name the same position in bytes, and a cap in bytes could not be stated in chunks.
- **A byte offset per terminal, the count of output bytes read from the PTY before a byte.**
  This is the chosen option.

### The output transport

- **The workspace event stream.**
  Rejected: terminal output is raw bytes at a rate no event log should carry, and a slow terminal client would be closed for the whole workspace.
- **Polling the snapshot.**
  Rejected: it loses the bytes between two polls, so a client cannot keep a byte-exact copy, and it repaints instead of streaming.
- **One WebSocket per terminal and client, with output in binary frames and control messages as JSON text frames.**
  This is the chosen option.

### The wire form of a snapshot

- **libghostty-vt's snapshot bytes.**
  Rejected: their format belongs to the linked libghostty-vt release and may change in any release (ADR 0028), so a client would need the same emulator build as the daemon.
- **A VT byte stream that repaints the screen.**
  Rejected: comparing two screens would need an emulator on the client, and the stream would be the daemon's own rendering choice.
- **A JSON cell grid, the content of `terminal::snapshot::Screen`.**
  This is the chosen option; libghostty-vt's bytes stay the daemon's internal persistence format.

### Where a terminal lives in the store

- **A row of `blocks` with a new block type.**
  Rejected: the step 1 `CHECK` admits `sql` and `table` only, and rebuilding `blocks` fails because `queries`, `artifacts` and `approvals` reference it: with `foreign_keys=ON`, a rename rewrites the children's references even with `legacy_alter_table`, and a drop leaves deferred violations (probed with SQLite 3.51.0 in a scratch database).
- **A table of its own, `terminals`, keyed by a `blk_` ID minted into `minted_ids`.**
  This is the chosen option.

### Input arbitration

- **One exclusive writer, a lock a client takes and releases.**
  Rejected: a client that disappears holds the lock until a timeout, and a person moving between devices would have to take it over.
- **Every principal the policy allows may write, each request written whole in arrival order.**
  This is the chosen option.

### Resize precedence

- **The smallest size of the attached clients.**
  Rejected: it needs the daemon to track which client shows which size, and a client that never resizes back would shrink the terminal for good.
- **One size per terminal, the last resize accepted.**
  This is the chosen option.

### Restart

- **Keep the process alive across a restart of the daemon.**
  Rejected: the PTY's controlling side belongs to the daemon process, so a new daemon could not take it back without a separate holder process, which ADR 0027 does not add, and ADR 0024 never restarts work.
- **Record every running terminal `interrupted` with its last persisted screen, start nothing.**
  This is the chosen option.

## Choice

### Terminal blocks

A terminal is a block of type `terminal`.
Its ID is its block's `blk_` ID, minted into `minted_ids` with the kind `blk`, so no new ID kind is needed.
Migration step 9 adds the `terminals` table: the command, its arguments, the absolute working directory, the names of the environment variables the process was given and never their values, the size, the scrollback cap, the state with the block lifecycle equal to it, the exit code or signal, the exit reason, the final output offset and the times; triggers keep the workspace, the session and what runs fixed and an ended row unchanged.
`Store::snapshot` lists terminal blocks with the other blocks, by creation time and then by ledger order.
Steps 1 to 8 are unchanged, and `SCHEMA_VERSION` is 9.

A terminal is created `running` and moves once, to `exited` when its process ends by itself or by a client's signal, with the reason `process_exited`, or to `interrupted` when the daemon stops it or finds it after a crash, with the reason `daemon_shutdown` or `daemon_restart`.
Each move is one `BEGIN IMMEDIATE` transaction with one event, `block.created` (with `block_type` `terminal`) at creation, `terminal.resized`, `terminal.exited` and `terminal.interrupted`; the service raises the advanced signal after the commit.
No event, record, query, artifact, block or approval is made from what a terminal prints: its output reaches the emulator, the output streams of its clients and the terminal's screen file, and nothing else.

### Output offsets and the sequence rule

Every output byte has an offset, the count of output bytes the host read from the PTY before it, from 0, as a `u64`.
One read task owns the PTY's read half, so it assigns each chunk its start offset, and the chunk travels with that offset to the replay ring, then to the emulator thread, then to the live readers.
The emulator thread keeps the offset of the end of what it was fed, and answers a snapshot together with that offset: the screen holds every byte before it and none from it on.

The rule: a client that takes a snapshot and then follows the output from the snapshot's `output_offset` receives every later byte exactly once, with no gap and no duplicate.
A subscription from an offset copies the bytes the ring still holds from that offset and subscribes to the live chunks under the ring's lock, and cuts the bytes it already yielded off a live chunk the copy also held.
A reader that falls behind the live channel catches up from the ring the same way; only one that falls behind past the ring is told so, never handed a chunk after a hole.

### The output stream

`GET /v1/terminals/{terminal_id}/output` is a WebSocket, one per terminal and client, behind the local token check or the device check as the event stream is.
The client's first message is `follow`, with the versions it speaks and the offset `from` to start at, usually a snapshot's `output_offset`.
The daemon answers `following` with the negotiated version, `from` and the terminal's current output offset, then sends the output as binary frames, each an 8-byte big-endian start offset followed by the bytes (`encode_output_frame`, `OutputFrame::decode`).
Control messages are JSON text frames: `following`, `resnapshot_required` with the lowest offset still held and the current one, `ended` with the state, exit status, reason and final offset, and `error`.

Each stream has its own queue of `OUTPUT_QUEUE_CHUNKS` (256) chunks of at most 16 KiB.
An offset older than the ring or past the output, a chunk that finds the client's queue full, and a subscription that fell behind the ring each end the stream with `resnapshot_required` and a close, after the bytes already queued and never after a gap; the terminal goes on, and the client takes a new snapshot and follows from its offset.
When the terminal ends, the stream sends every remaining byte, then `ended`, and closes with `terminal_ended` (4007); an ID that names no terminal closes with `unknown_terminal` (4006); a revoked device's stream closes with `device_revoked`, and a stopping daemon's with `going_away`.

### The wire snapshot and the exact screen

`GET /v1/terminals/{terminal_id}/snapshot` answers a `TerminalSnapshotResponse`: the terminal's ID and state, the `output_offset` the screen reflects, the screen, and, when asked with `?scrollback=<N>`, the text of at most N rows of history above the screen, oldest first, at most `MAX_SNAPSHOT_SCROLLBACK_ROWS` (10000).
The screen is a `TerminalScreen`: `rows`, `cols`, `alternate`, whether the alternate screen is active, `cursor` with its `row` and `col` from 0 at the top left, and `cells`, every cell of the active area row by row, each with its grapheme cluster `text` and its `style`: `fg` and `bg` (`default`, a `palette` index or an `rgb` color), `bold`, `italic`, `faint`, `inverse`, `underline` and `strikethrough`.
A default cell is the empty object, so a blank screen stays small.

"Exact screen" means that value: two screens are equal when every one of those fields is equal, cell for cell.
It does not cover the scrollback's styles, the terminal's modes, the title, the cursor's shape and visibility, hyperlinks, underline styles and colors, or any attribute the list above leaves out; ADR 0028's `Screen` makes the same choice for the same reason, that a person sees the same terminal.
A history row is plain text with no style: the history is for reading back, the screen for drawing.

### Persistence cadence

A running terminal's owner task persists its screen at most once every `PERSIST_INTERVAL` (500 ms), and only when its output offset or its size moved since the last write; it persists again when the process ended, by itself or killed by a graceful stop.
The file is `<state-dir>/terminals/<BLOCK_ID>/screen`, in directories created 0700, written 0600 under `screen.tmp`, synced, renamed into place and its directory synced, so a crash leaves the previous screen or the new one.
It holds the line `noetaxis-terminal-screen 1`, a JSON line with the libghostty-vt version, the output offset, the size, the scrollback rows and the snapshot's length, and then libghostty-vt's snapshot bytes; a snapshot that cannot be encoded leaves the previous file.
A file written by another libghostty-vt version than the one linked is refused with `terminal_screen_unavailable`, as ADR 0028 asked of any milestone that keeps snapshots across a restart.
The terminal's status answers `persisted_offset`, the offset of the screen last written.

So the last persisted screen of a running terminal lags its live screen by the output of at most one interval, 500 ms plus the time of the write, and by nothing once the output paused for an interval.
After a graceful stop the persisted screen is the final one; after `kill -9` it is the last one written before the kill.

### Input arbitration and retries

There is no exclusive writer: every principal the policy allows may write.
`POST /v1/terminals/{terminal_id}/input` carries standard base64 bytes, 1 to `MAX_TERMINAL_INPUT_BYTES` (65536) once decoded.
A terminal's input requests take one lock in the order they arrive, and each request's bytes are written whole under the PTY writer's own lock, which the terminal's replies (below) take too, so the bytes of two requests, or of a request and a reply, never mix.
A request whose bytes the process leaves unread holds that lock until the process reads them or ends, and the later requests wait behind it; once the process ended, by a signal, by itself or by the shutdown, the waiting request is refused with `terminal_not_running`.
Input records no event and is never stored.

Input and signals carry an idempotency key.
The service keeps, in memory and per terminal, the `RECENT_KEYS` (256) latest keys with the SHA-256 of each request's fingerprint and its response: a retry of a kept key answers the first response without writing or signalling again, and the same key with another request is `idempotency_key_reused`.
A key older than the 256 latest, or sent after a restart, is not recognized, and its retry writes again; a store write per keystroke was rejected as the cost of a longer memory.
A creation is a keyed store write like every other creation, whose fingerprint is the SHA-256 of its canonical text, so the store never holds a value of the environment.

The terminal's replies, such as the answers to device attribute and cursor position queries (`Event::PtyWrite`), are now written back to the PTY in order by a reply task with a queue of `REPLIES` (64); while the child leaves its input unread and the queue is full, a further reply is dropped with a warning instead of stalling the emulator.

### Resize precedence

A terminal has one size for every client, and the last resize the daemon accepted wins.
Resizes of a terminal take one lock; each resizes the emulator first, then the PTY, which sends `SIGWINCH` to the process, then records the size with one `terminal.resized` event.
A resize to the size the terminal has changes nothing and records no event, so a resize is idempotent by its own rule and takes no idempotency key.
The PTY's size is set with `TIOCSWINSZ` on a descriptor of its controlling side, beside the PTY writer's lock, so a resize never waits for an input the process leaves unread, and neither do the snapshots, status, signals and shutdown the terminal's owner serves after it.
It goes through rustix's safe `tcsetwinsize` (`rustix-1.1.6/src/termios/tc.rs`, line 223), as `pty-process`'s own `resize` does (`pty-process-0.5.4/src/sys.rs`, lines 29 to 34), so the workspace's `rustix` pin adds the `termios` feature, which `pty-process` already enables on the same `rustix` and which so adds no crate and no compile.
Sizes go from 1 to 500 rows and 1 to 1000 columns, 24 by 80 by default.

### Signals and exit

`POST /v1/terminals/{terminal_id}/signal` sends `interrupt`, `terminate`, `hangup` or `kill` (`SIGINT`, `SIGTERM`, `SIGHUP`, `SIGKILL`) through the terminal's owner; a name this version does not define is `invalid_request`.
When the process ends, the owner reaps it, waits up to `OUTPUT_END_GRACE` (2 s) for the rest of its output, persists the final screen, records `exited` with the exit code or signal, then ends the output streams, closes the PTY and leaves the registry.
From then on input, resize and signal are refused with `terminal_not_running`, so a signal never reaches a reaped process's reused ID, and the final screen stays readable from its file.

### Policy

The principal comes from the listener, the local owner or the authenticated device, never from the body.
Creating a terminal, sending input, resizing and signalling are decided by `ApprovalPolicy::decide(&ActionKind::TerminalInput, &principal)`, with the device's grant read from the store on a blocking thread at each request, so a grant or a revoke applies to the next request; any outcome but `Allow` is refused with `policy_denied` before anything is written, spawned or recorded.
Showing, taking a snapshot and following the output need only the device check of the remote listener.
The local owner is always allowed.

### Scrollback caps and the drop record

The cap is in bytes: `noetaxisd run --terminal-scrollback-bytes <BYTES>`, else `NOETAXIS_TERMINAL_SCROLLBACK_BYTES`, else 4194304 (4 MiB), a positive integer under the rules of the other settings of `run`.
A creation may lower it with `scrollback_max_bytes`; a value above the daemon's cap is lowered to it.
The cap bounds two things of each terminal:

- the emulator's history, set with libghostty-vt's `Terminal::set_scrollback_max_bytes`, which the binding documents as "an estimate: libghostty prunes at page granularity (about 400 KiB)", so the rows kept are the newest and their bytes may run somewhat past the cap;
- the replay ring in memory, which keeps the last cap bytes of output.

The drop record is `TerminalDrop` in the terminal's status: `dropped_output_bytes`, how many bytes from offset 0 the ring no longer holds, from which offset on the output can still be followed, and `scrollback_rows`, how many rows of history the emulator keeps now.
On disk, the screen file of a terminal of `rows` by `cols` takes at most `screen_file_bound`: the cap, plus `SCREEN_FILE_PAGE_BYTES` (4 MiB) for a page past the cap, plus `SCREEN_FILE_CELL_BYTES` (32) per cell of the screen.
These bounds are measured on vt-1.0.1, not documented by libghostty-vt: a screen of 500 by 1000 cells, each with its own direct color, encoded to about 7 MB, 14 bytes a cell, and histories kept under caps of 64 KiB to 4 MiB to about 1.4 MB.
At start the daemon removes every entry of `terminals/` that names no terminal of the store and every leftover `screen.tmp`, so the directory holds at most one file per terminal.

### The environment

The process's environment is built from the creation request alone: `env_clear`, then each variable the request names, with the value it gives, or with the daemon's own value when it gives none, left out when the daemon has none, then `TERM` set to `xterm-256color` (`TERM_VALUE`).
Nothing else of the daemon's environment reaches it, not `PATH` or `HOME` either.
A name must be non-empty, hold no `=` or NUL character, appear once and not be `TERM`, and a value holds no NUL character.
A name any registered source of any workspace uses as its `env` password reference is refused with `invalid_request`, so the daemon never hands a source password to a process.
The working directory is the request's absolute path, else the home directory of the user the daemon runs as.
The record keeps the names, never the values, and a value's `Debug` shows `[REDACTED]`.

### Restart and shutdown

No terminal outlives the daemon that runs it, and nothing starts a terminal's process again, as ADR 0024 decided for queries.

On SIGTERM or SIGINT, the owner of each live terminal sees the service leave `Serving`, kills the process with `SIGKILL` and reaps it, waits up to `OUTPUT_END_GRACE` for its remaining output, persists the final screen, records `interrupted` with the reason `daemon_shutdown`, the status it reaped and its final offset and one `terminal.interrupted` event, ends the output streams with `going_away` and closes the PTY.
It holds the admission of the creation that started it, so this happens within the shutdown's work deadline (`SHUTDOWN_WORK_DEADLINE`, 10 s).

When `noetaxisd run` starts, after queries are interrupted and before anything listens, `terminals::recover` records every terminal still recorded `running`, which only a killed daemon leaves, `interrupted` with the reason `daemon_restart`, no exit status, the offset of its persisted screen (0 without one) as its final offset and one `terminal.interrupted` event, each exactly once.
It starts no process and signals no recorded process ID, since another process may hold that ID by then.
From then on the terminal's snapshot is its persisted screen, and input, resize and signal are refused with `terminal_not_running`.

### The protocol change

The change is additive to version 1, as [ADR 0036](0036-agent-query-operation-is-additive-to-protocol-version-1.md) decided for the agent query, and `PROTOCOL_VERSION` stays 1:

- seven new paths, the `TERMINAL*_PATH` constants of `noetaxis_protocol::local`, with the new block type `terminal` in the snapshot's block list;
- three new event types, `terminal.exited`, `terminal.interrupted` and `terminal.resized`, which a reader of an earlier version skips;
- four new error codes, `unknown_terminal` (404), `terminal_not_running` (409), `terminal_spawn_failed` (422) and `terminal_screen_unavailable` (500), which it keeps as unknown codes;
- two new close reasons, `unknown_terminal` (4006) and `terminal_ended` (4007), on the new stream only;
- the new stream's messages, each with a `type` tag, a type a reader does not know parsing as `Unknown`, and states, reasons, signals, exit statuses and colors it does not know kept as `Unknown`.

[docs/protocol/v1.md](../protocol/v1.md), "Terminals", documents each operation with marked examples, and the protocol crate still depends only on `serde`, `serde_json` and `thiserror`.

### The client

`noetaxis daemon terminal create|show|snapshot|attach|input|resize|signal` works as a local client and with `--device`.
A terminal prints as one line, `terminal <ID> state=<STATE> exit=<code:N|signal:N|unknown|-> reason=<REASON|-> size=<ROWS>x<COLS> output_offset=<N> persisted_offset=<N|-> dropped_output_bytes=<N> scrollback_rows=<N> session=<SESSION_ID> command=<COMMAND>`, and a snapshot as a header line and its rows, drawn from the protocol's cell grid alone.
`attach` repaints from a snapshot and writes the raw output from its offset, each byte once, taking a new snapshot on `resnapshot_required`; when stdin and stdout are a terminal it puts the terminal in raw mode with `stty` and forwards keystrokes, Ctrl-] detaching.

### CI

The new tests are ordinary tests of the workspace: the daemon's `tests/terminals.rs`, `tests/terminals_remote.rs` and `tests/terminals_recovery.rs`, and the CLI's `tests/daemon_terminal.rs`.
They run in the `Test` step of the `rust` job of `.github/workflows/ci.yml`, `cargo test --workspace`, with no new step and no new job; none is ignored or compiled out on Linux, and they need no PostgreSQL service.
The closing milestone of Phase 5 adds the daemon's `tests/terminal_marker.rs`, the secret marker test of terminal blocks, which runs in the same step the same way and needs no PostgreSQL service either.
The `rust` and `rust-duckdb-only` jobs keep their names and their 30-minute timeouts.
They add no dependency, so the `Test` step compiles DuckDB and libghostty-vt no second time: it still reuses the `Lint` step's build of both under `CARGO_BUILD_TARGET`, as ADR 0028, "CI", recorded.
The last recorded `rust` job took 17 min 22 s (ADR 0028, run 50234795558, before the MCP, agent query and approval milestones).
The first CI runs that contain them, on pull request #36, 2026-12-19:

| Run | Commit | `rust` job | `Lint` | `Test` | `rust-duckdb-only` job |
| --- | --- | --- | --- | --- | --- |
| 50431577897 | cc07743 | 24 min 25 s, failed | 16 min 16 s | 7 min 33 s, failed | 11 min 37 s |
| 50439290303 | 81675c9 | 19 min 18 s | 10 min 49 s | 5 min 49 s | 8 min 55 s |

The first run failed two terminal tests, which 81675c9 fixed (ADR 0028 and "Evidence" above); its `Test` step stopped at the first failing test binary, so its time is not the whole step.
The `Lint` step, which compiles the same crates in both runs, took 16 min 16 s and then 10 min 49 s, so the runner's speed alone moves the job by about 5 minutes; the slower figure still leaves the job under its 30-minute timeout.

## Trade-offs

A client that falls behind is told to take a new snapshot rather than given every byte, so a slow client may see the screen jump instead of every intermediate frame.
The replay ring holds up to the scrollback cap of output in memory for each running terminal, 4 MiB by default, besides the emulator's own history.
The JSON cell grid is larger than libghostty-vt's bytes and carries no mode or extra attribute, in exchange for a format a client reads with no emulator and the protocol crate can version.
Persisting at most every 500 ms costs one snapshot encode and one synced write per interval for a busy terminal, and leaves up to one interval unpersisted at a crash.
Input keys are kept in memory only, so a retry after a restart or past 256 later requests writes again; resize takes no key, since its own rule makes a repeat harmless.
Every allowed principal may type at once, so two people typing in one terminal interleave their requests, each request whole.
The last resize wins, so a small client can shrink a terminal that a large one shows.

## Limitations

- A process that ignores `SIGHUP` outlives a daemon killed with `kill -9`: the PTY closes with the daemon and the system sends `SIGHUP`, which normally ends it, and the restarted daemon never signals a recorded process ID because of PID reuse.
  No test can show the orphan's absence for such a process; the leak tests show it for a shell that does not ignore the signal.
- A granted device runs any program as the daemon's user on the daemon's machine, with that user's privileges, and can read every file that user can, the state directory's files included; the environment allowlist keeps the daemon's own variables out of the process, not those files ([threat model](../security/threat-model.md), "Remote command execution").
- An idempotency key of input or a signal is forgotten past 256 later keys of the terminal or at a restart.
- The scrollback cap is an estimate on the emulator side, pruned a page of about 400 KiB at a time, and the on-disk bound rests on measurements of vt-1.0.1.
- The persisted screen is readable only by the libghostty-vt version that wrote it; after an upgrade of `ghostty-vt`, the snapshot of an ended terminal is `terminal_screen_unavailable`.
- "Exact screen" covers the fields of `TerminalScreen`; modes, the title, cursor shape and the attributes it leaves out are not carried or compared.
- A terminal's output is not encrypted at rest; its screen file is protected by the state directory's modes.
- Windows is not supported, as ADR 0028 says.

## Reversibility

The `terminals` table is migration step 9; a later step can add columns, and the wire types gain fields a reader of version 1 ignores.
Switching the output stream to another transport, or adding one, is a new path; the offset rule does not change with it.
The cell grid can gain fields for more attributes; removing one would be a new version.
Keeping input keys in the store would be additive to the retry rule.
The defaults and bounds are constants of `src/service/terminals.rs`, `src/terminal.rs` and `noetaxis_protocol::terminal`.
Keeping a process alive across a restart would need a holder process outside the daemon and a decision of its own.

## Evidence

Each test below exists under `crates/`, checked with `grep -rn 'fn <name>' crates`, and none is ignored.
[docs/cross-device-tests.md](../cross-device-tests.md), "Terminal blocks", maps the cross-device cases to them with their labels.

- Exact screen after a disconnect, the snapshot's wire form:
  `crates/noetaxis-daemon/tests/terminals.rs`, `a_second_client_restores_the_exact_screen_after_the_first_disconnected`, which compares every cell, every style, the cursor and the alternate flag of the protocol snapshot with a screen the test writes from the program, after the first client is gone and before the program redraws;
  `crates/noetaxis-daemon/tests/terminals_remote.rs`, `a_device_restores_the_exact_screen_after_the_first_client_disconnected`, the same for an enrolled device over TLS, then following to the end and reading the final screen after a restart;
  `crates/noetaxis-cli/tests/daemon_terminal.rs`, `a_snapshot_prints_the_full_screen_a_program_drew_after_its_attached_client_ended`.
- The sequence rule and the transport:
  `crates/noetaxis-daemon/tests/terminals.rs`, `two_attached_clients_receive_identical_bytes`, `a_snapshot_taken_mid_output_and_the_stream_from_its_offset_end_at_the_terminals_screen` and `a_client_that_does_not_keep_up_is_told_to_take_a_new_snapshot`;
  `crates/noetaxis-daemon/tests/terminal.rs`, `a_snapshot_taken_mid_output_and_the_output_from_its_offset_hold_every_later_byte_once`, `an_offset_older_than_the_replay_ring_is_refused_and_the_drop_is_reported` and `a_reader_that_fell_behind_catches_up_from_the_ring_or_is_told_it_lagged`;
  unit tests `terminal::tests::output_frames_carry_their_offset_big_endian_before_the_bytes` and `terminal::tests::the_output_stream_skips_unknown_messages_and_carries_type_tags` in `crates/noetaxis-protocol/src/terminal.rs`.
- Resize precedence:
  `crates/noetaxis-daemon/tests/terminals.rs`, `a_resize_reaches_the_process_and_the_next_snapshot`, where the child's own `WINCH` trap reports the new size, and `the_last_resize_of_two_clients_wins`;
  `crates/noetaxis-daemon/tests/terminals_recovery.rs`, `a_terminal_whose_input_waits_still_resizes_snapshots_and_takes_a_kill` and `a_graceful_stop_while_a_terminals_input_waits_records_daemon_shutdown`, where an input larger than the PTY's input buffer waits for a process in raw mode that never reads while a resize, a snapshot, the status, a `kill` signal and a graceful stop are each answered;
  `crates/noetaxis-daemon/tests/terminal.rs`, `a_resize_and_a_signal_do_not_wait_for_a_write_the_child_leaves_unread`, which also checks that the waiting input ends once the process is reaped.
  On Linux that input once never ended: the kernel answered every write `EAGAIN` and kept reporting a hangup, the write retried until Tokio's cooperative budget ran out, and the wait for the reap, under the same budget, never ran; it now waits outside the budget (`tokio::task::unconstrained`), as "Writing" in `crates/noetaxis-daemon/src/terminal/pty.rs` describes.
  CI run 50431577897 hung there; in a native `linux/arm64` container `rust:1.100.1-bookworm` with every CPU busy, three copies of the test binary at a time hung within 15 to 36 rounds in each of four tries before the change, with one worker inside `write` returning `EAGAIN` and another receiving `EPOLLHUP` over and over (`strace`), and passed 150 rounds of three after it (2026-12-19).
- Input arbitration and retries:
  `crates/noetaxis-daemon/tests/terminals.rs`, `two_clients_inputs_each_arrive_whole`;
  unit test `service::terminals::tests::recent_keys_answer_the_same_request_refuse_another_and_stay_bounded` in `crates/noetaxis-daemon/src/service/terminals.rs`;
  `crates/noetaxis-daemon/tests/terminal.rs`, `the_child_reads_the_terminals_answers_to_its_cursor_position_queries_in_order`, for the replies written back.
- Exit:
  `crates/noetaxis-daemon/tests/terminals.rs`, `an_exit_by_code_and_by_signal_is_recorded_and_the_final_screen_stays_readable`;
  `crates/noetaxis-cli/tests/daemon_terminal.rs`, `terminals_are_created_typed_into_resized_signalled_and_shown_with_their_events`.
- Scrollback caps, the drop record and the on-disk bound:
  `crates/noetaxis-daemon/tests/terminals.rs`, `a_small_scrollback_cap_keeps_the_newest_history_and_bounds_the_files`;
  `crates/noetaxis-daemon/tests/terminal.rs`, `output_past_a_small_scrollback_cap_drops_the_oldest_history_and_reports_the_drop`;
  `crates/noetaxis-daemon/tests/logging.rs`, `a_terminal_scrollback_cap_that_is_not_a_positive_integer_is_refused_and_documented`;
  unit tests `service::terminals::tests::the_documented_bounds_hold` and `service::terminals::tests::a_creation_is_checked_and_its_scrollback_lowered_to_the_cap` in `crates/noetaxis-daemon/src/service/terminals.rs`, and `transport::http::tests::a_snapshot_takes_whole_rows_of_history_lowered_to_the_most` in `crates/noetaxis-daemon/src/transport/http.rs`.
- Output is never a structured result:
  `crates/noetaxis-daemon/tests/terminals.rs`, `output_shaped_like_results_and_events_creates_nothing_but_terminal_events`;
  unit test `event::tests::terminal_events_carry_no_output_and_their_close_reasons_have_private_codes` in `crates/noetaxis-protocol/src/event.rs`.
- Policy:
  `crates/noetaxis-daemon/tests/terminals_remote.rs`, `terminal_input_from_a_device_follows_its_grant`, with a real `noetaxisd device grant-terminal-input` and `revoke-terminal-input`;
  `crates/noetaxis-cli/tests/daemon_terminal.rs`, `a_snapshot_prints_the_full_screen_a_program_drew_after_its_attached_client_ended`, whose enrolled device without the grant reads the screen and has its input and its creation refused with `policy_denied`.
- The environment:
  `crates/noetaxis-daemon/tests/terminals_remote.rs`, `a_terminals_environment_holds_only_the_named_variables_and_no_secret`, which plants a marker in the daemon's environment under a source's password reference and scans the process's output, every file of the state directory, the terminal's files included, every event and the log at `trace`, each scan first shown to find a planted marker;
  `crates/noetaxis-daemon/tests/terminal.rs`, `a_child_has_only_the_environment_working_directory_and_descriptors_it_was_given`;
  unit tests `service::terminals::tests::the_environment_holds_only_the_given_names_and_term` and `service::terminals::tests::a_variable_a_source_reads_its_password_from_is_never_given` in `crates/noetaxis-daemon/src/service/terminals.rs`, and `terminal::tests::an_environment_value_never_shows_in_debug_and_names_are_checked` in `crates/noetaxis-protocol/src/terminal.rs`.
- Persistence, restart and shutdown:
  `crates/noetaxis-daemon/tests/terminals_recovery.rs`, `kill_9_of_the_daemon_leaves_a_running_terminal_interrupted_once_with_its_persisted_screen` and `a_graceful_stop_leaves_a_running_terminal_interrupted_once_with_its_final_screen`, with a real SIGKILL and a real SIGTERM of the daemon process and a cell for cell comparison after the restart;
  `crates/noetaxis-daemon/tests/shutdown.rs`, `a_shut_down_service_interrupts_its_live_terminal_and_ends_its_output_going_away`;
  unit test `service::terminals::tests::a_screen_file_header_reads_back_and_a_foreign_screen_is_refused` in `crates/noetaxis-daemon/src/service/terminals.rs`;
  `crates/noetaxis-daemon/tests/terminal.rs`, `the_linked_libghostty_vt_reports_its_version`.
- No zombie and no leaked descriptor, measured from outside the daemon with `ps` and `/proc/<PID>/fd` or `lsof`:
  `crates/noetaxis-daemon/tests/terminals_recovery.rs`, `a_reaped_terminal_leaves_no_zombie_and_no_descriptor`, `a_graceful_stop_with_a_running_terminal_leaves_no_zombie_and_no_descriptor` and `kill_9_and_a_restart_leave_no_zombie_and_no_descriptor`;
  `crates/noetaxis-daemon/tests/terminal.rs`, `the_whole_output_of_a_child_that_ends_at_once_is_read_once_it_was_reaped`.
- The store:
  `crates/noetaxis-daemon/tests/store.rs`, `a_terminal_is_created_once_per_key_in_an_open_session_with_its_block_created_event`, `every_terminal_transition_records_exactly_one_event_and_an_ended_terminal_refuses_every_other`, `a_running_terminal_is_interrupted_exactly_once` and `a_snapshot_lists_terminal_blocks_with_the_other_blocks_in_creation_order`;
  `crates/noetaxis-daemon/tests/store_migrations.rs`, `the_store_is_at_version_9_with_keys_sources_queries_device_secret_hashes_attributions_query_policies_approvals_and_terminals_by_step`, `a_version_8_store_with_data_is_migrated_to_version_9_with_its_data_intact` and `the_terminals_table_keeps_what_a_terminal_runs_and_ends_it_once`;
  unit tests `store::terminals::tests::stored_names_parse_back_and_match_the_protocol`, `store::terminals::tests::an_exit_status_has_its_wire_form` and `store::terminals::tests::an_interruption_carries_its_reason_and_a_restart_no_status` in `crates/noetaxis-daemon/src/store/terminals.rs`, and `store::records::tests::the_event_kinds_are_the_protocol_event_types_in_order` in `crates/noetaxis-daemon/src/store/records.rs`.
- The additive protocol change:
  unit tests `error::tests::terminal_codes_have_their_wire_names_and_differ_from_internal` in `crates/noetaxis-protocol/src/error.rs` and, in `crates/noetaxis-protocol/src/terminal.rs`, `terminal::tests::every_terminal_record_and_body_round_trips_and_ignores_unknown_fields`, `terminal::tests::a_default_cell_is_an_empty_object_and_every_style_field_is_kept`, `terminal::tests::states_reasons_and_signals_have_their_wire_names_and_keep_unknown_text`, `terminal::tests::exit_statuses_are_tagged_by_kind_and_keep_an_unknown_kind`, `terminal::tests::sizes_are_bounded_and_default_to_24_by_80`, `terminal::tests::base64_follows_the_rfc_4648_vectors_and_round_trips_every_byte` and `terminal::tests::base64_refuses_every_text_that_is_not_canonical`;
  `crates/noetaxis-protocol/tests/doc_completeness.rs`, `version_1_document_names_every_error_code_event_type_close_code_stream_message_and_path`, and `crates/noetaxis-protocol/tests/doc_examples.rs`, `every_protocol_document_example_parses_as_its_marked_type`.
- The client:
  `crates/noetaxis-cli/tests/daemon_terminal.rs`, `the_help_lists_the_terminal_group_and_its_lines`;
  unit tests `daemon_terminal::tests::a_terminal_prints_as_one_line_with_its_state_exit_offsets_and_drop_record`, `daemon_terminal::tests::a_snapshot_prints_its_header_and_rows_as_text_or_with_styles` and `daemon_terminal::tests::a_repaint_places_every_run_and_ends_at_the_cursor` in `crates/noetaxis-cli/src/daemon_terminal.rs`.

Upstream facts: libghostty-vt's scrollback cap is documented in the binding's `Terminal::set_scrollback_max_bytes` (`ghostty-vt-0.9.0+ghostty-vt.1.0.1/src/terminal.rs`, under `~/.cargo/registry`), quoted in the module documentation of `crates/noetaxis-daemon/src/terminal/emulator.rs`; `Event::PtyWrite` is the binding's event of the replies; `env_clear`, `env` and `current_dir` are those of pty-process 0.5.4's `Command`, which is tokio's.
