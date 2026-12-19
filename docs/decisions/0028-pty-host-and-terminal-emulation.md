# ADR 0028: PTY host and terminal emulation

Status: Accepted (2026-12-18), amended by 0040

## Context

Phase 5 adds persistent PTY sessions ([master-prompt.md](../master-prompt.md) section 27), and section 17 asks to keep four concerns apart: PTY ownership, terminal process management, terminal emulation state and terminal rendering.
The execution host owns the terminal process, clients render the terminal state and send authorized input, and the terminal must support resize and reconnection.
[ADR 0027](0027-phase-5-crate-boundary.md) puts the PTY host and the terminal emulation in the module `terminal` of `noetaxis-daemon`.

The emulator is libghostty-vt, decision 9 of [technology-evaluation.md](../architecture/technology-evaluation.md) ("Terminal integration: libghostty-vt only").
Section 10 of that document records that its 1.0 release made the library and its C ABI stable, with one exclusion: the snapshot byte format "may change in any release".
Two crates offer a safe Rust API over it, `libghostty-vt` 0.2.2 and `ghostty-vt` 0.9.0+ghostty-vt.1.0.1, and both publish a `rust-version` above the workspace's 1.89.

The first Phase 5 milestone has to prove, with executed tests on macOS and on Linux, two things the later milestones stand on.
First, that a child can be spawned on a PTY, read, written, resized so that the child itself sees `SIGWINCH`, signaled and reaped under Tokio, with no zombie and no leaked file descriptor.
Second, that the output of an alternate-screen program, fed into a libghostty-vt terminal, gives a snapshot, taken after the first reader left, that restores to the same screen cell for cell with the cursor.
The repository forbids `unsafe` code and lint suppressions (AGENTS.md, "Code rules"), so neither the PTY nor the binding may need either.

This record decides the binding, the PTY crate, how the module separates its concerns, the snapshot format, and what Zig and CI need.

## Alternatives

### The libghostty-vt binding

Both were built on macOS 26.7.1 on Apple Silicon with Rust 1.100.1, each in a throwaway project outside the repository, on 2026-12-18, and the one that built was run.

- **`libghostty-vt` 0.2.2, with `libghostty-vt-sys` 0.2.2** (repository field `https://github.com/uzaaft/libghostty-rs`, MIT OR Apache-2.0, `rust-version` 1.90).
  - Build: its build script clones `https://github.com/ghostty-org/ghostty.git` with `git clone --filter=blob:none --no-checkout` and checks out the pinned commit `a887df42c56f6de86c0fe6da9c4eeca37931e083` at build time (`libghostty-vt-sys-0.2.2/build.rs`, lines 6 and 7, and `fetch_ghostty`, lines 357 to 394), then runs `zig build` on every target, with no prebuilt library (line 144).
    Zig resolves Ghostty's packages from the network unless `GHOSTTY_ZIG_SYSTEM_DIR` names a package directory (lines 163 to 181).
  - Linked version: that Ghostty commit, which is not a libghostty-vt release tag.
  - Result with Zig 0.17.1: the clone succeeded and `zig build` failed with `src/build/zig.zig:13:9: error: Your Zig version v0.17.1 does not meet the required build version of v0.15.2`, and the build script panicked with `zig build failed with status exit status: 1` (`build.rs`, line 403).
  - Result with Zig 0.15.2, downloaded for this test only: Zig's own build runner failed to link on this macOS release, `error: undefined symbol: __availability_version_check` and the same for `_fork`, `_free`, `_getcwd`, `_waitpid` and other libc symbols, and the build script panicked with `zig build failed with status exit status: 2`.
  - Serialize and restore: its safe API has no snapshot, serialize or decode function; a search of its `src/` for them finds only `TrackedGridRef::snapshot` (`libghostty-vt-0.2.2/src/screen.rs`, line 193), which turns a tracked grid reference into an untracked one, and the key, mouse, focus and paste encoders.
    Restoring would need a format of this repository's own, rebuilt by writing VT sequences into a new terminal.
  - Rejected: it does not build here with either Zig, it needs Zig and the network on every platform, and it cannot snapshot a terminal.
- **`ghostty-vt` 0.9.0+ghostty-vt.1.0.1, with `ghostty-vt-sys` of the same version** (repository field `https://github.com/prabirshrestha/gpui-cn`, Apache-2.0, `rust-version` 1.96; its build script says it is adapted from `libghostty-vt-sys` 0.2.2, `ghostty-vt-sys-0.9.0+ghostty-vt.1.0.1/build.rs`, line 35).
  - Build: `GHOSTTY.lock` pins the official libghostty-vt release `vt-1.0.1`, version 1.0.1, commit `108cacb17ed8990840cd14abfce43d8ed8503ca1`, with the sha256 of each release file: the source tarball, the Zig package tarball, the macOS and iOS XCFramework and the Windows archives (`ghostty-vt-sys-0.9.0+ghostty-vt.1.0.1/GHOSTTY.lock`).
    On macOS, iOS and Windows GNU the build script downloads the release's prebuilt static library from `https://release.files.ghostty.org/libghostty-vt/1.0.1`, checks its sha256 and links it, with no Zig; on Linux and Windows MSVC it downloads the source tarball and the package tarball, checks both, and builds the library with `zig build --system`, so Zig fetches nothing else (`ghostty-vt-sys` `README.md`, the target table, and `build.rs`, lines 1 to 33 and 895 to 900).
    It refuses any Zig but 0.17.x (`build.rs`, `resolve_zig` at line 968 and `check_zig_version` at lines 1006 to 1014).
    `GHOSTTY_RELEASE_DIR` reads the release files from a directory instead of the network, and `GHOSTTY_VT_FROM_SOURCE=1` builds from source on a target that has a prebuilt library (`build.rs`, lines 122 to 140, and the table of variables in `README.md`).
    Its Rust bindings are generated from the pinned headers and committed, so the build needs no bindgen or Clang (`README.md`, lines 18 and 19).
  - Linked version: libghostty-vt 1.0.1; the build script prints `cargo:rustc-env=GHOSTTY_VT_VERSION=1.0.1` and `cargo:rustc-env=GHOSTTY_VT_COMMIT=108cacb17ed8990840cd14abfce43d8ed8503ca1`.
  - Result: the default build on macOS linked the prebuilt library without Zig, and `GHOSTTY_VT_FROM_SOURCE=1` with Zig 0.17.1 built it from the source tarball in 1 min 48 s of wall clock for the whole throwaway project, with the same results; in a native `linux/arm64` container (`rust:1.100.1-bookworm`, `/bin/sh` being `dash`) the source build with the checked Zig 0.17.1 tarball succeeded and the terminal tests of this repository passed three times in a row.
  - Serialize and restore: `snapshot::encode(&Terminal) -> Result<Bytes>` (`ghostty-vt-0.9.0+ghostty-vt.1.0.1/src/snapshot.rs`, line 37) and `snapshot::Decoder::new(reader) -> Result<Decoder>` (line 147) with `Decoder::decode(self) -> Result<Terminal>` (line 208), which builds a new terminal from the bytes alone.
  - Chosen.

### The PTY crate

- **`portable-pty` 0.9.0** (MIT, no `rust-version` published).
  Its PTY hands out a reader and a writer as `Box<dyn std::io::Read + Send>` and `Box<dyn std::io::Write + Send>` (`portable-pty-0.9.0/src/lib.rs`, lines 97 and 102), so every PTY would hold a blocking thread for its reads under Tokio, and its child's `wait` blocks as well (line 138).
  Section 9 of the evaluation records no crates.io release of it since 2025-02-11.
  Rejected.
- **`rustix` alone.**
  It opens a PTY pair safely (`openpt`, `grantpt` and `unlockpt`, as `pty-process-0.5.4/src/sys.rs`, lines 11 to 16, uses them), but the child must become a session leader with the PTY as its controlling terminal between `fork` and `exec`, and the hook that runs code there, `pre_exec`, is an `unsafe` function: `pty-process` makes that call itself, `unsafe { self.inner.pre_exec(session_leader) }`, with `setsid` and `TIOCSCTTY` (`pty-process-0.5.4/src/command.rs`, line 190; `src/sys.rs`, lines 149 to 155), and passes the hook on to its own callers only as an `unsafe fn pre_exec` (`src/command.rs`, line 214).
  Built on `rustix` alone, that call would be in this repository.
  Rejected for spawning; used for signals, see "Choice".
- **`nix` 0.32.0.**
  `forkpty` is an `unsafe fn` (`nix-0.32.0/src/pty.rs`, line 351), and `openpty` (line 256) is safe but leaves the same `pre_exec` step to the caller.
  Rejected.
- **`pty-process` 0.5.4 with its `async` feature** (MIT, no `rust-version` published, edition 2024).
  `open()` returns a PTY pair (`src/pty.rs`, line 12), `Pty::resize` sets the window size (line 45), `Pty::into_split` gives owned read and write halves that implement Tokio's `AsyncRead` and `AsyncWrite` (lines 62, 231 and 255), and the write half resizes too (line 250), and `Command::spawn(pts)` returns a `tokio::process::Child` that is a session leader with the PTY as its controlling terminal, with the `unsafe` `pre_exec` call inside the crate (`src/command.rs`, lines 128 to 133 and 178 to 192).
  Chosen.

## Choice

### Dependencies

- `ghostty-vt = { version = "=0.9.0", default-features = false }` in the root `[workspace.dependencies]`, used by `noetaxis-daemon` only.
  The pin is exact because the snapshot format belongs to the linked libghostty-vt release (see "Snapshots"), and the default `kitty-graphics` feature is off because nothing uses it.
- `pty-process = { version = "0.5.4", features = ["async"] }`, used by `noetaxis-daemon` only.
- `rustix = { version = "1.1.6", features = ["process"] }`, already in `Cargo.lock` at that version through `pty-process`, for the safe `kill_process` (`rustix-1.1.6/src/process/kill.rs`, line 16) that sends a signal Tokio's `Child` cannot send, and `Pid::from_raw` (`src/pid.rs`, line 43); a `Child` has `id`, `start_kill`, `kill`, `wait`, `try_wait` and `wait_with_output` and no other way to signal, and `start_kill` is the equivalent of `SIGKILL` on Unix (`tokio-1.54.2/src/process/mod.rs`, `impl Child` from line 1215, the documentation of `start_kill` at lines 1240 to 1247).
- Tokio's `io-util` and `process` features in the daemon's manifest entry.

### Separation of concerns

The module `terminal` keeps the concerns of section 17 apart; the fourth, rendering, belongs to clients and is not in the daemon.

- **PTY ownership and process management: `terminal::pty`.**
  `PtyProcess::spawn(PtyCommand)` opens the PTY, sets its size and spawns the child on it as a session leader, so the kernel sends the child `SIGWINCH` when the size changes.
  It keeps the write half and the child, and hands out the read half as a `PtyReader`.
  pty-process opens the controlling side without `O_CLOEXEC` and sets `FD_CLOEXEC` with a second call (`pty-process-0.5.4/src/sys.rs`, lines 10 to 20), so a child forked in between would keep another terminal's descriptor after `exec`; `spawn` holds a process-wide lock from opening the PTY until the child is spawned, so no two spawns of the module overlap there.
  A descriptor the daemon inherited from whatever started it has no `FD_CLOEXEC` unless that starter set it, and safe Rust cannot reach a descriptor it does not own, so `spawn`, holding the same lock, first marks every descriptor of the process from 3 up `FD_CLOEXEC` with `close_fds::CloseFdsBuilder::cloexecfrom` (`close_fds-0.3.2/src/closefds/mod.rs`, line 87), one `close_range` call with `CLOSE_RANGE_CLOEXEC` on Linux (`src/closefds/cloexec.rs`, lines 10 to 27); it closes none of them.
  CI found the gap: on the GitHub runner, `cargo test` handed the terminal test binary two descriptors without the flag, and its PTY children kept them (run 50431577897, `a_child_has_only_the_environment_working_directory_and_descriptors_it_was_given`).
  `write`, `resize`, `signal` (`SIGHUP`, `SIGINT`, `SIGTERM` or `SIGKILL`), `wait`, which awaits and reaps the child and returns `Exit::Code` or `Exit::Signal`, and `shutdown`, which sends `SIGKILL` to a child that has not ended and reaps it.
  A reaped child is never signaled again, because its process ID may belong to another process by then.
  Dropping a `PtyProcess` whose child was not reaped sends `SIGKILL` at once and hands the child to a task on the current runtime that reaps it; without a runtime, Tokio's `kill_on_drop` and its orphan queue are the last resort (`tokio-1.54.2/src/process/unix/reap.rs`, lines 117 to 129).
  A read that finds the child's side closed ends the output: Linux reports it as `EIO`, macOS as the end of the file.
- **Emulation state: `terminal::emulator`.**
  The binding's handles are neither `Send` nor `Sync`, because the C API is not thread-safe (`ghostty-vt-0.9.0+ghostty-vt.1.0.1/src/lib.rs`, lines 27 to 29), so an `Emulator` creates its terminal on a thread of its own, `noetaxis-terminal`, and keeps it there.
  Everything else reaches that thread through a bounded channel of requests: feed bytes, resize, take a snapshot, read the screen; requests are served in the order they were sent.
  One task owns the `PtyReader` and reads chunks of at most 16 KiB (`READ_CHUNK_BYTES`); it sends each chunk to the terminal first, waiting while the channel is full, so a terminal that falls behind holds back the reads and, through the PTY, the child, and only then to the readers.
- **Readers.**
  A reader subscribes to a Tokio `broadcast` channel of `OUTPUT_CHUNKS` (1024) chunks and gets the output from the next chunk on.
  A reader that falls behind loses the oldest chunks and is told how many; the terminal never does.
  So the terminal follows the child whether or not anyone reads, a reader that comes and goes changes nothing the terminal sees, and a snapshot asked for after a reader saw a chunk holds that chunk.
- **The host: `TerminalHost`.**
  It joins a `PtyProcess` and an `Emulator` of the same size.
  `resize` resizes the terminal first and the PTY second, so whatever the child draws for the new size lands on a terminal that already has it.
  If the PTY cannot be resized, the terminal is resized back, so both keep the size they had; only if that fails too do the two sizes differ until a later resize succeeds.
  `shutdown` kills and reaps the child, then stops the read task, which closes the PTY.
- **Terminal events.**
  libghostty-vt queues what the output asks of its host, such as the answer to a device attributes query, a bell or a new title.
  The terminal's thread drains and drops them after each chunk; writing the answers back to the PTY is left to the milestone that attaches clients.
  [ADR 0040](0040-persistent-terminal-blocks.md) now writes the answers (`Event::PtyWrite`) back to the PTY and drops only the other events.

The module documentation of `crates/noetaxis-daemon/src/terminal.rs` and its three submodules is the specification of this behavior.

### Snapshots

A `Snapshot` is libghostty-vt's own snapshot, the bytes `snapshot::encode` returns, copied into a `Vec<u8>`.
The binding describes it as "an ordered, CRC-protected binary record stream that holds everything needed to render and resume a terminal, including any unfinished VT parser input, followed by older scrollback pages" (`ghostty-vt-0.9.0+ghostty-vt.1.0.1/src/snapshot.rs`, lines 3 to 5).

- What it carries: in the binding's words, everything libghostty-vt needs to render and resume the terminal, including parser input that has not finished and the older scrollback pages, with a history for the primary and for the alternate screen (`Decoder::history_rows_primary` and `history_rows_alternate`, `src/snapshot.rs`, lines 306 to 315).
  The tests of this milestone show that it carries the size, the active screen, the cursor and the text and style of every cell of the active area.
- What it does not carry: anything of the host.
  The child process, the PTY, its size as the kernel holds it, the chunks readers have not read, how the child ended, and the terminal events the thread dropped are not in it.
- Restore: `Snapshot::restore` decodes the bytes with `Decoder::new` and `decode` into a new libghostty-vt terminal, which shares nothing with the terminal that was encoded, and reads its `Screen`.
  `Snapshot::from_bytes` and `into_bytes` carry the bytes in and out, so a restore needs nothing but them.
  The module does not use `Decoder::from_slice`, which panics when libghostty-vt cannot allocate the decoder (`src/snapshot.rs`, lines 124 to 136); `Decoder::new` returns that failure as an error.
- Unfinished input: libghostty-vt encodes a terminal whose parser is in the middle of a sequence only when it tracked the unfinished bytes from before they were written (`src/snapshot.rs`, lines 7 to 9; `Terminal::set_continuation_max_bytes`, `src/terminal.rs`, line 803).
  Every terminal of the module tracks up to `CONTINUATION_BYTES` (64 KiB), so a snapshot taken when a read ended inside an escape sequence still encodes; a snapshot asked for while a longer sequence is unfinished, such as a large clipboard write split by a read, fails with an error until the sequence ends.
- What the tests compare: `Screen`, a plain value read through the binding's safe API, holds the number of rows and columns, whether the alternate screen is active, the cursor row and column, and, for every cell of the active area, its grapheme cluster and its foreground and background colors, bold, italic, faint, inverse, underline and strikethrough.
  Two screens are equal when a person would see the same terminal.
  The scrollback, the terminal's modes and the style attributes `Screen` leaves out are not compared by any test.

**Stability.**
The snapshot is an internal format of the daemon, not a file format and not part of the session protocol.
Section 10 of the evaluation records that libghostty-vt's snapshot byte format "may change in any release", which its 1.x ABI promise excludes.
The binding adds no promise of its own: it ties the format to the libghostty-vt release it links, which its version metadata names (`ghostty-vt` 0.9.0+ghostty-vt.1.0.1 links vt-1.0.1), so the workspace pins it with `=`.
So a snapshot is for the daemon process, or the daemon build, that took it; a milestone that keeps snapshots across a restart must store them with the libghostty-vt version and treat bytes of another version as unreadable, and an upgrade of `ghostty-vt` is a change of its own that names this caveat.

### Zig

`ghostty-vt-sys` needs Zig 0.17.x where it builds libghostty-vt from source, which is Linux among the targets this repository builds; macOS links the prebuilt library and needs no Zig.
The repository pins Zig 0.17.1, the release `brew install zig` installed on 2026-12-18 and the one CI installs:

- On macOS, Zig is needed only to rehearse the Linux build with `GHOSTTY_VT_FROM_SOURCE=1`.
- On Linux, Zig 0.17.1 must be on `PATH`, or named by `ZIG`, for any build of `noetaxis-daemon`, and so for the workspace commands; the core's own commands never build the binding.
- The build of the binding also downloads from `release.files.ghostty.org`, the prebuilt library on macOS and the source and package tarballs on Linux, each checked against `GHOSTTY.lock`; with no network, `GHOSTTY_RELEASE_DIR` names a directory that holds them.

### `rust-version`

`ghostty-vt` and `ghostty-vt-sys` publish `rust-version = "1.96"`, above the workspace's 1.89, so ADR 0002's rule raises the workspace value to 1.96; [ADR 0029](0029-rust-version-1-96.md) records the raise.

### CI

The `rust` job of `.github/workflows/ci.yml` gets one step, `Install Zig`, after `Setup Rust` and before `Format`, so before `Lint`, the first step that builds the binding.
It downloads `https://ziglang.org/download/0.17.1/zig-x86_64-linux-0.17.1.tar.xz`, checks the sha256 `3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a` that `https://ziglang.org/download/index.json` lists for it (read on 2026-12-18), unpacks it under `$RUNNER_TEMP`, appends its directory to `$GITHUB_PATH` and prints `zig version`.
It uses no third-party action and no cache, and the job keeps its name and its 30-minute timeout.
The existing `Lint` step builds the binding and lints the module and its tests, and the existing `Test` step runs `tests/terminal.rs` and `tests/terminal_leaks.rs` through `cargo test --workspace`; they need neither the PostgreSQL service nor `noetaxisd`.
The `Test` step does not build libghostty-vt again: with `CARGO_BUILD_TARGET` set, `cargo test` after `cargo clippy --all-targets` reuses the `ghostty-vt-sys` build script run of the clippy build.
In the CI run below, the `Test` step's log goes from `Compiling ghostty-vt-sys` to `Compiling ghostty-vt` in 2 seconds and from `Compiling libduckdb-sys` to `Compiling duckdb` in under one, where the `Lint` step spent minutes, so neither C++ nor Zig ran twice; the same check passed earlier in a throwaway project on macOS.
The `rust-duckdb-only` job builds only `noetaxis-core`, which never depends on the binding, so it installs no Zig and is unchanged.
Neither job compiles DuckDB a second time: the daemon's features are still unified with the CLI's in the workspace steps ([ADR 0016](0016-daemon-crate-boundary-and-process-model.md), "CI").

**Timing record.**
The last figures this repository records are those of the first CI run with the daemon, on pull request #34 at commit 5ad627b: the `rust` job took 16 min 55 s, its `Lint` step 10 min 27 s and its `Test` step 4 min 32 s (ADR 0016, "CI").
The latest run before this module is that of pull request #35 at commit 915a162 (run 50140141349, 2026-12-17): the `rust` job took 13 min 27 s, its `Lint` step 8 min 2 s and its `Test` step 3 min 51 s, and the `rust-duckdb-only` job 13 min 26 s.

The first run with the terminal module is that of pull request #36 at commit fe34ce1 (run 50234795558, 2026-12-18, `ubuntu-latest`), and it passed:

| Job or step | 915a162 | fe34ce1 | Difference |
| --- | --- | --- | --- |
| `rust` job | 13 min 27 s | 17 min 22 s | +3 min 55 s |
| `Install Zig` | none | 5 s | +5 s |
| `Lint` | 8 min 2 s | 11 min 17 s | +3 min 15 s |
| `Test` | 3 min 51 s | 4 min 10 s | +19 s |
| `rust-duckdb-only` job | 13 min 26 s | 13 min 5 s | none; the job does not build the module |

Nearly all of the added time is the `Lint` step, the first that builds libghostty-vt from source with Zig; in its log the `ghostty-vt-sys` unit starts at 05:48:27 and the daemon is checked at 05:58:18, beside DuckDB's C++ compile, so the two builds overlap and the log alone does not split the time between them.
Both jobs stay within their 30-minute timeout, the `rust` job with about 12.5 minutes to spare.
Each job compiles DuckDB once and the `rust` job builds libghostty-vt once, as the `Test` step's log above shows.
A single run on a shared runner is one sample; the difference between the two runs of the `rust-duckdb-only` job, which builds the same thing, shows about 20 seconds of noise.
The local figures recorded before the run, 1 min 48 s for the Zig build of a throwaway project on a 10-core Apple M5 and 406 s for a cold `cargo test -p noetaxis-daemon --test terminal --test terminal_leaks --no-run` in a native `linux/arm64` container, are superseded by it.

## Trade-offs

The chosen binding comes from a repository that is neither Ghostty's nor this project's; it is pinned exactly, and its build script checks every file it downloads against the sha256 values of the official release.
The build of the daemon now downloads from `release.files.ghostty.org`, and on Linux needs Zig 0.17.1, which a C or Rust toolchain alone does not provide.
One thread per terminal keeps the binding's non-`Send` handles legal without `unsafe`, at the cost of a thread and a channel hop per request; the bounded request channel makes a slow terminal slow the child rather than grow memory.
Readers lose chunks when they fall more than 1024 behind, which keeps memory bounded and is safe only because a reader can always ask for a snapshot.
A snapshot's format is opaque to this repository and unstable across releases, in exchange for a restore that libghostty-vt's own encoder and decoder perform, unfinished input included.
`Screen` compares a subset of what a snapshot holds, so a difference in the scrollback or the modes would not fail the tests.

## Limitations

- The `ghostty-vt-sys` README says "macOS is the only supported runtime in this release; the others build in CI" (`ghostty-vt-sys-0.9.0+ghostty-vt.1.0.1/README.md`, line 100); on Linux the evidence is this repository's own tests in the native `linux/arm64` container and in CI.
- A local `linux/amd64` container under Rosetta on Apple Silicon could not build libghostty-vt: Zig's build runner stopped with `rosetta error: bss_size overflow` and the build script reported `zig build failed with status signal: 5 (SIGTRAP)`; this is an emulator limitation, and the x86_64 Linux evidence is CI's.
- Terminal events are dropped, so a program that waits for the answer to a device attributes query waits until a later milestone writes the answers back.
  Resolved by [ADR 0040](0040-persistent-terminal-blocks.md): the answers are written back to the PTY.
- A snapshot taken while more than 64 KiB of one escape sequence is unfinished fails until the sequence ends.
- Windows is not supported: the module uses Unix PTYs, signals and exit statuses.
- The spawn lock covers the module's own spawns and those of Agent blocks only: a fork elsewhere in the process while a PTY is being opened could still inherit its controlling side.
  The daemon forks nowhere else today; code that adds a fork must take the same lock or open its descriptors with `O_CLOEXEC` in one call.
  No test reproduces the race, whose window is two system calls; the lock is shown by reading the code.
- Nothing is persisted: terminals, snapshots and output live in the daemon process, and no screen survives a restart.
  Resolved by [ADR 0040](0040-persistent-terminal-blocks.md): each terminal's screen is persisted in the state directory with the libghostty-vt version that wrote it, and a screen of another version is refused as unreadable.

## Reversibility

The binding is used in two files, `terminal/emulator.rs` and `terminal/snapshot.rs`; replacing it with another libghostty-vt binding changes those two files and the root pin.
Switching emulators is not reversible this way, and decision 9 of the evaluation does not allow it; if libghostty-vt stops being usable, the recorded fallback to propose is `alacritty_terminal` (technology-evaluation.md, section 13), which would need a decision of its own.
The PTY crate is used in `terminal/pty.rs` only.
Raising Zig is a change of the CI step and of AGENTS.md, made together with the `ghostty-vt` upgrade that needs it.
No snapshot is stored anywhere yet, so the snapshot format can change freely until a milestone persists snapshots.
Since [ADR 0040](0040-persistent-terminal-blocks.md) persists them with the libghostty-vt version, a change of the format makes the screens of ended terminals unreadable, not wrong.

## Evidence

Tests, in `crates/noetaxis-daemon/tests/`, run with `cargo test -p noetaxis-daemon --test terminal --test terminal_leaks`, each on a multi-thread Tokio runtime with real `/bin/sh` children, every wait on a marker in the output or on the child's exit with the deadline of `tests/terminal_support/mod.rs`, never a fixed sleep:

- Spawn and read: `spawn_and_read_the_childs_output` (`tests/terminal.rs`).
- Write: `write_reaches_the_child_which_echoes_it`; the terminal's own echo prints `ping`, and only the child prints `got[ping]`.
- Resize: `resize_sends_sigwinch_and_the_child_reports_the_new_size`; the child's `WINCH` trap prints `winch[30 100]` from `stty size`, so both the signal and the new size come from the child, and the terminal reports 30 rows and 100 columns.
  After the resize the test writes one empty line: a `SIGWINCH` that reaches the shell between its `ready` and its next `read` only marks the trap pending, and the trap then runs when that `read` returns; without the line, one run in a stress run of six copies under load timed out.
- Signal: `signal_ends_the_child_with_a_signal_exit_status`; `SIGTERM` ends the child with `Exit::Signal`, and a second signal to the reaped child is refused.
- Reap and exit code: `a_child_that_exits_on_its_own_is_reaped_with_its_exit_code`; `exit 7` gives `Exit::Code(7)`, again on a second `wait` and on `shutdown`.
- Snapshot and restore: `snapshot_after_the_first_reader_left_restores_the_alternate_screen_cell_for_cell`; a program enters the alternate screen of a 10 by 40 PTY, draws four words, one bold and red, and parks the cursor; the first reader reads up to the program's last bytes and is dropped, then the snapshot is taken, and the screen restored from its bytes alone equals the live terminal and a screen the test writes from what the program draws, every cell, the alternate screen flag and the cursor at row 5, column 11 counted from 0.
- Unfinished input: `snapshot_while_the_output_stops_inside_an_escape_sequence`; the output stops inside `ESC [ 3 ;`, and the snapshot still encodes and restores to the live screen.
  With `CONTINUATION_BYTES` set to 0 in a local mutation run that was reverted, this test failed with `Emulator(Snapshot(Encode(InvalidValue)))`.
- No inherited descriptor: `a_descriptor_inherited_without_close_on_exec_does_not_reach_a_pty_child` (`tests/terminal_leaks.rs`) gives the test process a descriptor without `FD_CLOEXEC` (rustix's `dup`), has a PTY child report whether it holds that descriptor number, and checks that the spawn marked the descriptor `FD_CLOEXEC` and left it open.
  It runs under the lock of the leak tests, because any spawn marks every descriptor of the process: when it was a test of `tests/terminal.rs`, another test's spawn marked the descriptor before its own check once under load, in the ship gate of 2026-12-19.
  With the `cloexecfrom` call removed in a local mutation run that was reverted, the child printed `kept` and the test failed.
  `a_child_has_only_the_environment_working_directory_and_descriptors_it_was_given` (`tests/terminal.rs`) still compares the descriptors of a PTY child with those of a reference that closed every one above 2.
- No zombie and no descriptor, one test per case in `tests/terminal_leaks.rs`: `no_zombie_and_no_descriptor_after_the_child_exited_and_was_reaped`, `no_zombie_and_no_descriptor_after_shutdown_while_the_child_ran` and `no_zombie_and_no_descriptor_after_drop_while_the_child_ran`.
  They are plain `#[test]` functions: each first takes a process-wide `std::sync::Mutex`, only then builds its own multi-thread runtime, and drops that runtime before it releases the lock, so no other test's runtime opens or closes a descriptor while one test counts, and a failed case does not hide the others.
  On its runtime, each test counts the `/dev/fd` entries after a warm-up child and before its PTY is opened, and after its case the count is back to that value and the child's process ID is gone, `kill(pid, 0)` failing with `ESRCH`, which a zombie would not.
  In local mutation runs that were reverted, a leaked descriptor per spawn failed all three tests, and a drop that forgot the child (`std::mem::forget` of it in `PtyProcess::drop`) failed the drop test only.

Runs:

- macOS 26.7.1, Apple M5, Rust 1.100.1, 2026-12-18: the command above passed three times in a row, and six copies of each test binary at once, repeated 20 times, passed every time.
  With the leak cases as three tests, the command passed three times in a row, 7 and 3 tests each time, and six copies of `tests/terminal_leaks.rs` at once passed 300 runs of 300, then 600 runs of 600 beside 14 busy processes.
- Native `linux/arm64` container `rust:1.100.1-bookworm`, kernel 7.0.14-linuxkit, `/bin/sh` being `dash`, 2026-12-18: libghostty-vt built from the vt-1.0.1 source tarball with the checked Zig 0.17.1, and the command passed three times in a row, 7 and 2 tests each time, when the leak cases were two tests.
  This is supporting evidence; the Linux record is the CI run of "CI".
- CI on `ubuntu-latest` (x86_64), pull request #36 at commit fe34ce1, run 50234795558, 2026-12-18: the `rust` job passed, with Zig 0.17.1 installed and checked, libghostty-vt built from source, and the `Test` step running `tests/terminal.rs` (7 tests) and `tests/terminal_leaks.rs` (1 test), all ok, beside the rest of the workspace.
  That run predates the split of the leak cases into three tests; the CI record of the three tests is the run of the commit that contains them.

Crate sources, relative to `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` and read on 2026-12-18:

- `ghostty-vt-sys-0.9.0+ghostty-vt.1.0.1/GHOSTTY.lock`: the pinned release, commit and sha256 values; `build.rs`, lines 1 to 35, 122 to 140, 895 to 900, 968 and 1006 to 1014; `README.md`, lines 13 to 27 and 100; `Cargo.toml`, `rust-version`, `links = "ghostty-vt"`, `license`, `repository` and the build dependencies.
- `ghostty-vt-0.9.0+ghostty-vt.1.0.1/src/snapshot.rs`, lines 3 to 9, 37, 124 to 136, 147, 208 and 306 to 315; `src/lib.rs`, lines 27 to 29; `src/terminal.rs`, `Terminal::new` (line 172), `vt_write` (237), `events` (271), `resize` (295), `grid_ref` (349), `cols` (530), `rows` (534), `cursor_x` (546), `cursor_y` (550), `active_screen` (594) and `set_continuation_max_bytes` (803); `src/screen.rs`, `GridRef::style` (77) and `graphemes` (96); `Cargo.toml`, `rust-version`, `license`, `repository` and the features.
- `libghostty-vt-sys-0.2.2/build.rs`, lines 6, 7, 144, 163 to 181, 357 to 394 and 403; `libghostty-vt-0.2.2/src/screen.rs`, line 193; both `Cargo.toml`, `rust-version`.
- `pty-process-0.5.4/src/pty.rs`, lines 12, 45, 62, 231, 250 and 255; `src/command.rs`, lines 128 to 133, 178 to 192 and 214; `src/sys.rs`, lines 11 to 16 and 149 to 155.
- `rustix-1.1.6/src/process/kill.rs`, lines 16 and 65; `src/pid.rs`, line 43.
- `portable-pty-0.9.0/src/lib.rs`, lines 97, 102 and 138; `nix-0.32.0/src/pty.rs`, lines 256 and 351.
- `tokio-1.54.2/src/process/unix/reap.rs`, lines 117 to 129; `src/process/mod.rs`, `impl Child` from line 1215 and lines 1240 to 1247.
- [technology-evaluation.md](../architecture/technology-evaluation.md), sections 9 and 10, decision 9, and section 13, which lists every candidate with the reason it is used or rejected.
