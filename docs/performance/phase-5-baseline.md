# Phase 5 performance baseline

This file records the measurements Phase 5 adds for the noetaxis daemon, `noetaxisd`, and its client `noetaxis`: the latency of a small query through the `execute_query` MCP tool beside the session protocol and the CLI on the same source, the echo latency of a terminal block, the snapshot size and snapshot time of a full-screen terminal, the idle resident memory with one terminal and one Agent block, and the release binary sizes of `noetaxisd` and `noetaxis`.
The numbers are a baseline, not targets: no threshold, gate or test asserts any of them, and a later measurement that differs is a new data point, not a failure.
It is a measured record, not a claim about any later commit: any change under `crates/*/src` or to a manifest (`Cargo.toml`, `Cargo.lock` or `crates/*/Cargo.toml`) after the measured commit must be followed by a new measurement and an update of this file.
The Phase 4 record, [phase-4-baseline.md](phase-4-baseline.md), stays the record of Phase 4; the same run printed its seven values again, and they are listed here as data of this commit, not as a change to that record.

## Result

Every value below is copied from the output of one run of `scripts/perf-baseline.sh` on the machine described under "How it was measured"; nothing is estimated.

| Measurement | Value | Unit | Method | Runs |
| --- | --- | --- | --- | --- |
| query latency through the MCP tool | 16.00 | ms | On the daemon, workspace, session, registered source and SQL of the protocol and CLI lines, one `noetaxis mcp --state-dir <DIR> --workspace <ID> --session <ID>` child, driven over a pair of FIFOs with newline-delimited JSON-RPC, answers `initialize` and receives `notifications/initialized` once, before any timed run; a run is the time from writing one `tools/call` of `execute_query`, with an idempotency key of its own, to reading its response line; median | 10 runs |
| query latency through the protocol | 27.84 | ms | As in the Phase 4 record: `noetaxis daemon query run <BLOCK_ID>`, then `noetaxis daemon query show <QUERY_ID>` until it prints `completed`, then `noetaxis daemon artifact page <ARTIFACT_ID>`, each a new client process; median | 10 runs |
| query latency through the CLI | 8.47 | ms | As in the Phase 4 record: `noetaxis query <SOURCE> <SQL>` on the same source and SQL, one new process; median | 10 runs |
| terminal echo latency | 8.74 | ms | A terminal block runs `/bin/sh -c '/bin/stty raw -echo && printf ... && exec /bin/cat'`, so the echo is the bytes `cat` writes back, and one `noetaxis daemon terminal attach --read-only <ID>` child follows it with its stdout on a FIFO; a run is the time from right before `noetaxis daemon terminal input --escapes <ID> '<echo-N>\n'`, one new client process, to reading the line of the attach stream that holds `<echo-N>`; median, after one untimed run | 10 runs |
| terminal snapshot size | 10928 | bytes | `wc -c` of the output of `noetaxis daemon terminal snapshot --styles <ID>` for a terminal block of 50 rows and 200 columns on its alternate screen, every cell of every row drawn by a `/bin/sh` printf loop, each row in a foreground color | 1 |
| terminal snapshot time | 11.94 | ms | The time of the same `noetaxis daemon terminal snapshot --styles <ID>`, one new client process; median | 10 runs |
| idle resident memory with one terminal and one Agent block | 18672 | KiB | `ps -o rss= -p <PID>` of a daemon started with `--claude-code <STAND_IN>` on a new state directory, with one workspace, one session, one terminal block running `/bin/cat` (24 rows, 80 columns) and one Agent block whose first turn the stand-in completed, read once the block is idle; median | 10 starts |
| release binary size of noetaxisd | 85294640 | bytes | `wc -c` of `target/release/noetaxisd` | 1 |
| release binary size of noetaxis | 81821840 | bytes | `wc -c` of `target/release/noetaxis` | 1 |

The source of the three query latencies is the committed SQLite fixture `crates/noetaxis-core/tests/fixtures/sample.db`, which is only read, and the SQL is `SELECT "Customer ID", email FROM Customers ORDER BY "Customer ID"`, four rows of two columns.
Before timing, the script checks that the artifact page of the protocol query and the artifact page of the MCP tool's query print the same rows as the CLI, so the three paths do the same work.
The three are timed in one loop, one run of each in turn, on the same daemon.

The MCP server's start is outside the interval on purpose: an agent such as Claude Code starts its MCP server once and keeps it running across tool calls, so the interval is what one tool call costs it.
It holds the JSON-RPC round trip over the server's stdin and stdout, the server's lookup of the source, the agent query request, the reads of the query's state until it is completed, the read of the artifact and of its first page, and the daemon's queueing and execution and the writing of the result to an artifact file, but no process start.
The tool reads the query's state, and when the query is not yet completed it pauses 10 ms before it reads again, doubling the pause up to 250 ms (`FIRST_POLL` and `MAX_POLL` in `crates/noetaxis-cli/src/mcp/tools.rs`), so a query not completed at the first read adds at least 10 ms to a run.
The protocol latency instead counts the start of every client process it runs and reads the state again as soon as the previous client exits, with no pause, so the two values measure different paths and their difference is not the cost of MCP alone.

The echo latency counts the start of the one `noetaxis daemon terminal input` client process each run uses, its request, the daemon's write to the pseudo-terminal, `cat` reading and writing the bytes back, the daemon's read and its forwarding to the attach stream, and the attach client writing them to its stdout.
`attach` sends no keystroke when its stdin and stdout are not a terminal, so the input goes through `terminal input`; the attach client only reads.
The terminal is raw and unechoed before the first run: the script waits until its snapshot shows the line `printf` writes after `stty`.

The snapshot size and time are those of the client's output with `--styles`, each row with the SGR sequences of its cells, since a full-screen program draws in colors; the script checks that the snapshot reports `alternate=true` and that the last row is drawn before it measures.

The Agent block needs no model call and no installed Claude Code: the daemon runs a stand-in as its Claude Code executable, a `/bin/sh` script the script writes into its scratch directory.
The stand-in reads the user message to the end of its stdin, which the daemon closes after writing it, then writes three stream-json lines, Claude Code's `system` line of subtype `init`, one `assistant` text line and a successful `result` line, and exits 0.
It starts no MCP server, so the turn records a transcript but runs no tool, and the memory is that of the daemon process alone, after one completed turn.

The clock is Perl's `Time::HiRes`, read in microseconds from one Perl process over a pair of FIFOs, so a reading costs a pipe round trip rather than the start of a process; its overhead, which every timed interval holds once, was 0.02 ms in this run.
Medians of an even number of runs are the mean of the two middle values, rounded down to a microsecond.

The timings vary from run to run, and more so on a loaded machine.
Three more runs of the same command right after the recorded one printed MCP tool latencies of 15.76, 15.48 and 15.97 ms, echo latencies of 8.55, 8.97 and 8.75 ms, snapshot times of 11.88, 12.07 and 11.81 ms and idle memories with one terminal and one Agent block of 18720, 18720 and 18696 KiB, so a difference of a few milliseconds or a few dozen KiB between two measurements says nothing on its own.

## How it was measured

- Commit measured: `3f5e6ddc058db7bdf4ed48a0ad341d2dbaeebcdd`.
  The first Phase 5 measurement was taken at `1b420444b8680b505085b0e75f7f5fe9f4c3b4d1`; commit `81675c9`, which fixed the two terminal tests CI run 50431577897 failed, changed `crates/noetaxis-daemon/src`, `Cargo.toml` and `Cargo.lock` after it, so the record was measured again at this commit, the first after that fix, and every value here is from the new run.
  The working tree was clean at that commit, as `git rev-parse HEAD` and `git status --short` printed it right before the run.
- Date: 2026-12-19.
- Machine: macOS 26.7.1 (build 25G241), `uname -sm` printed `Darwin arm64`; CPU `Apple M5` with 10 cores (`sysctl -n machdep.cpu.brand_string hw.ncpu`); memory 34359738368 bytes, 32 GiB (`sysctl -n hw.memsize`); `rustc 1.100.1 (20ddd0171 2026-11-25)`.
  `uptime` printed the load averages 3.70, 12.68 and 18.74 over 1, 5 and 15 minutes right before the run, and 3.56, 12.50 and 18.64 right after it; the higher 5- and 15-minute averages are the release build, the test runs and a Linux container that ended before it, the run waited until the 1-minute average was below 4, no other build or test ran during it, and the busiest process, `ps -Ao pcpu,comm -r` printed after the build and before the run, was a virtual machine of `Virtualization.framework` at 22% of one core.
- Build: `cargo build --release -p noetaxis-daemon -p noetaxis-cli`, with the default release profile, which the workspace manifest does not change.
  Run at the measured commit right before the measurement, it found both binaries up to date with the sources of that commit and rebuilt nothing.
- Command, run from the repository root right after that build:

  ```sh
  bash scripts/perf-baseline.sh --bin-dir target/release --runs 10
  ```

  Without `--bin-dir` the script runs the same build itself and uses `target/release`; `--runs 10` is the default.
  The run exited 0, left no `noetaxisd` process running and no file outside `target/`, and printed:

  ```text
  startup time to ready: 25.45 ms (median of 10 starts)
  idle resident memory: 15472 KiB (median of 10 starts)
  release binary size of noetaxisd: 85294640 bytes
  query latency through the protocol: 27.84 ms (median of 10 runs)
  query latency through the CLI: 8.47 ms (median of 10 runs)
  protocol minus CLI latency: 19.36 ms (difference of the medians of 10 runs)
  clock overhead: 0.02 ms (median of 10 readings)
  query latency through the MCP tool: 16.00 ms (median of 10 runs, server started once)
  terminal echo latency: 8.74 ms (median of 10 runs)
  terminal snapshot size: 10928 bytes (50x200 alternate screen, every cell drawn, --styles)
  terminal snapshot time: 11.94 ms (median of 10 runs)
  idle resident memory with one terminal and one Agent block: 18672 KiB (median of 10 starts, Claude Code stand-in)
  release binary size of noetaxis: 81821840 bytes
  ```

The first seven lines are the Phase 4 measurements, taken with the methods [phase-4-baseline.md](phase-4-baseline.md) describes, and the last six are those of Phase 5.
The script needs bash 3.2 or later, Perl with `Time::HiRes`, `mkfifo`, `mktemp`, `ps`, `sort` and `wc`, and no Docker and no Claude Code.
It works in a new directory under `target/tmp/perf-baseline/`, which it removes on every exit path with the attach and MCP children and the daemon it started; a daemon that stops kills the processes of its terminal blocks.
The test `the_phase_5_baseline_record_names_its_commit_its_script_and_every_label_the_script_prints` in `crates/noetaxis-daemon/tests/performance_record.rs` checks that this file names a full commit hash and the script, and that every label the script prints appears here at the start of a printed line, and `the_performance_baseline_record_names_its_commit_its_script_and_every_measurement_the_script_prints` checks that the script prints the Phase 4 labels followed by the Phase 5 labels; neither asserts a measured value.

## CI

No CI job measures these values, and none is added in Phase 5.
The reasons the Phase 4 record gives under "CI" hold for every value here: no CI job builds release binaries, a release build would need a job of its own with one more cold compile of DuckDB's C++ whose duration on the runner has never been measured, shared runners make millisecond timings vary by more than the differences this record is meant to show, and no CI run has measured these values, so no CI numbers exist to compare with.
The stand-in would let the Agent block measurement run on a runner without Claude Code, but that removes none of those reasons.

Re-measure on a machine of the same class, with the build command and the command line above, after any change under `crates/*/src` or to `Cargo.toml`, `Cargo.lock` or `crates/*/Cargo.toml`, and update this file with the new commit, date and values.
