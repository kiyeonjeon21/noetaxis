# Phase 4 performance baseline

This file records four measurements of the noetaxis daemon, `noetaxisd`, and its client at the end of Phase 4: the startup time to ready, the idle resident memory, the release binary size and the added latency of a small query through the session protocol beside the CLI.
The numbers are a baseline, not targets: no threshold, gate or test asserts any of them, and a later measurement that differs is a new data point, not a failure.
It is a measured record, not a claim about any later commit: any change under `crates/*/src` or to a manifest (`Cargo.toml`, `Cargo.lock` or `crates/*/Cargo.toml`) after the measured commit must be followed by a new measurement and an update of this file.

## Result

Every value below is copied from the output of one run of `scripts/perf-baseline.sh` on the machine described under "How it was measured"; nothing is estimated.

| Measurement | Value | Unit | Method | Runs |
| --- | --- | --- | --- | --- |
| startup time to ready | 23.00 | ms | From spawning `noetaxisd run --listen 127.0.0.1:0 --secret-backend file --state-dir <DIR>`, stdin from `/dev/null`, to reading its stdout line starting `noetaxisd ready ` through a FIFO with a blocking read; each start on a new, empty state directory, so the time includes creating the state directory and migrating a new store; median | 10 starts |
| idle resident memory | 14072 | KiB | `ps -o rss= -p <PID>` of each daemon of the startup runs, right after its readiness line and before any client request; median | 10 starts |
| release binary size of noetaxisd | 78782352 | bytes | `wc -c` of `target/release/noetaxisd` | 1 |
| query latency through the protocol | 26.41 | ms | With one daemon, workspace, session, registered source and SQL block prepared once, the time of `noetaxis daemon query run <BLOCK_ID>`, then `noetaxis daemon query show <QUERY_ID>` repeated until it prints `completed`, then `noetaxis daemon artifact page <ARTIFACT_ID>`, each a new client process; median | 10 runs |
| query latency through the CLI | 8.33 | ms | The time of `noetaxis query <SOURCE> <SQL>` on the same source and SQL, one new process; median | 10 runs |
| protocol minus CLI latency | 18.08 | ms | The protocol median minus the CLI median | 10 runs each |
| clock overhead | 0.02 | ms | The interval between two back-to-back readings of the script's clock, which every timed interval above holds once; median | 10 readings |

The source of both query latencies is the committed SQLite fixture `crates/noetaxis-core/tests/fixtures/sample.db`, which is only read, and the SQL is `SELECT "Customer ID", email FROM Customers ORDER BY "Customer ID"`, four rows of two columns.
Before timing, the script checks that the artifact page and the CLI print the same rows, so both paths do the same work.
The protocol latency counts every client process it starts, and the CLI latency counts one, so the difference holds the start of the extra client processes, the version negotiation of each, the daemon's queueing and the writing of the result to an artifact file and reading it back.
The time between two `query show` calls is not fixed: the script reads the state again as soon as the previous client exits, with no sleep.

The clock is Perl's `Time::HiRes`, read in microseconds from one Perl process over a pair of FIFOs, so a reading costs a pipe round trip rather than the start of a process.
Medians of an even number of runs are the mean of the two middle values, rounded down to a microsecond.

## How it was measured

- Commit measured: `3944ff5dc10260a6d0afa00c9a446bb401d8cc5a`, on the run branch of Phase 4.
  `git diff --quiet 3944ff5 HEAD -- Cargo.toml Cargo.lock 'crates/*/Cargo.toml' 'crates/*/src/*'` exited 0 at the commit that adds this file, so the binaries are built from the same code; that commit adds this file, the script and a test that reads both, and nothing a binary is built from.
  The working tree held only the uncommitted script and that test, `git rev-parse HEAD` printed the measured commit, and the release build reported `Finished` with nothing to rebuild right before the run.
- Date: 2026-12-18.
- Machine: macOS 26.7.1 (build 25G241), `uname -sm` printed `Darwin arm64`; CPU `Apple M5` with 10 cores (`sysctl -n machdep.cpu.brand_string hw.ncpu`); memory 34359738368 bytes, 32 GiB (`sysctl -n hw.memsize`); `rustc 1.94.1 (e408947bf 2026-03-25)`.
  Right before the run, `uptime` printed the load averages 5.08, 108.67 and 132.58 over 1, 5 and 15 minutes, because builds of other working copies had loaded the machine until a few minutes earlier.
  The 1-minute load average was 4.75 right after the run, which took less than a minute.
- Build: `cargo build --release -p noetaxis-daemon -p noetaxis-cli`, with the default release profile, which the workspace manifest does not change.
- Command, run from the repository root right after that build:

  ```sh
  bash scripts/perf-baseline.sh --bin-dir target/release --runs 10
  ```

  Without `--bin-dir` the script runs the same build itself and uses `target/release`; `--runs 10` is the default.
  The run exited 0, left no `noetaxisd` process running and no file outside `target/`, and printed:

  ```text
  startup time to ready: 23.00 ms (median of 10 starts)
  idle resident memory: 14072 KiB (median of 10 starts)
  release binary size of noetaxisd: 78782352 bytes
  query latency through the protocol: 26.41 ms (median of 10 runs)
  query latency through the CLI: 8.33 ms (median of 10 runs)
  protocol minus CLI latency: 18.08 ms (difference of the medians of 10 runs)
  clock overhead: 0.02 ms (median of 10 readings)
  ```

The script needs bash 3.2 or later, Perl with `Time::HiRes`, `mkfifo`, `mktemp`, `ps`, `sort` and `wc`, and no Docker.
It works in a new directory under `target/tmp/perf-baseline/`, which it removes on every exit path with the daemon it started.
The test `the_performance_baseline_record_names_its_commit_its_script_and_every_measurement_the_script_prints` in `crates/noetaxis-daemon/tests/performance_record.rs` checks that this file names a full commit hash and the script, and that every label the script prints appears both in the script and here; it asserts no measured value.

## CI

No CI job measures these values, and none is added in Phase 4.
Measuring them in CI is not practical for four reasons.

- No CI job builds release binaries: every job of `.github/workflows/ci.yml` builds with the debug or test profile, and the values above are those of a release build.
- A release build would need a job of its own, with one more cold compile of DuckDB's C++, which took 14 min 16 s on `ubuntu-latest` in the debug-profile build of the workspace `cargo clippy` step of pull request #31 ([ADR 0007](../decisions/0007-embedded-duckdb.md), "Build time"); the duration of a release compile on the runner has never been measured.
  Locally, the release build above took 7 min 48 s on a cold target directory while builds of other working copies loaded the same machine, so it is no estimate for the runner either.
- Shared runners run beside other workloads, so millisecond timings taken on them would vary from run to run by more than the differences this record is meant to show.
- The run branch has not run on GitHub, so no CI numbers exist for it.

Re-measure on a machine of the same class, with the build command and the command line above, after any change under `crates/*/src` or to `Cargo.toml`, `Cargo.lock` or `crates/*/Cargo.toml`, and update this file with the new commit, date and values.
