#!/usr/bin/env bash
# Takes the Phase 4 performance baseline of noetaxisd and prints one labeled line
# per measured value.
#
# Usage:
#   bash scripts/perf-baseline.sh [--bin-dir DIR] [--runs N]
#
#   --bin-dir DIR  the directory that holds the release noetaxisd and noetaxis to
#                  measure; without it, the script runs
#                  `cargo build --release -p noetaxis-daemon -p noetaxis-cli` and uses
#                  target/release
#   --runs N       how many runs each median is taken over (default 10)
#
# It measures, in a scratch directory made with mktemp -d under
# target/tmp/perf-baseline/:
#   1. startup time to ready: the time from a clock reading right before spawning
#      `noetaxisd run --listen 127.0.0.1:0 --secret-backend file --state-dir <DIR>`,
#      stdin from /dev/null, to its stdout line starting `noetaxisd ready `, read
#      through a FIFO with a blocking read; the median of N starts, each on a new
#      state directory;
#   2. idle resident memory: `ps -o rss= -p <PID>` of each of those daemons once it
#      is ready and before any client request, the median of the N values;
#   3. release binary size of noetaxisd: `wc -c` of the binary;
#   4. the latency of one small query on the committed SQLite fixture
#      crates/noetaxis-core/tests/fixtures/sample.db, through the protocol and through
#      the CLI. With one daemon, workspace, session, registered source and SQL block
#      prepared once, the protocol latency is the time of
#      `noetaxis daemon query run`, then `noetaxis daemon query show` repeated until
#      the query is completed, then `noetaxis daemon artifact page`; the CLI latency
#      is the time of `noetaxis query <same source> <same SQL>`. Each is the median of
#      N runs, and their difference is the protocol median minus the CLI median.
# It also prints the clock overhead, the median of N intervals between two
# back-to-back readings of the clock, which every timed interval holds once.
#
# The clock is Perl's Time::HiRes (`perl -MTime::HiRes=time`), in microseconds, which
# the base system of macOS and of most Linux distributions ships. One Perl process
# answers every reading over a pair of FIFOs, so a reading costs a pipe round trip,
# well under a millisecond, rather than the start of a process.
# The script needs bash 3.2 or later, perl with Time::HiRes, mkfifo, mktemp, ps, sort
# and wc, and no Docker.
# A trap stops the daemon it started (SIGTERM, then a wait on its PID) and the clock
# process, and removes the scratch directory on every exit path, so it leaves no
# noetaxisd of its own and no file outside target/ (and nothing in the --bin-dir
# directory).
# No measured value makes it fail: it exits non-zero only when a step cannot run.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly ROOT
readonly OUT_DIR="${ROOT}/target/tmp/perf-baseline"
readonly SOURCE_PATH="${ROOT}/crates/noetaxis-core/tests/fixtures/sample.db"
readonly QUERY_SQL='SELECT "Customer ID", email FROM Customers ORDER BY "Customer ID"'
readonly READY_PREFIX="noetaxisd ready "
readonly READY_TIMEOUT_SECONDS=60
readonly QUERY_TIMEOUT_SECONDS=60
readonly DEFAULT_RUNS=10

log() {
  printf 'perf-baseline: %s\n' "$*" >&2
}

die() {
  log "$*"
  exit 1
}

usage() {
  cat >&2 <<'EOF'
usage: bash scripts/perf-baseline.sh [--bin-dir DIR] [--runs N]

  --bin-dir DIR  the directory of the release noetaxisd and noetaxis to measure
                 (default: build them with cargo build --release into target/release)
  --runs N       how many runs each median is taken over (default 10)
EOF
  exit 2
}

bin_dir=""
runs="$DEFAULT_RUNS"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir)
      [[ $# -ge 2 ]] || usage
      bin_dir="$2"
      shift 2
      ;;
    --runs)
      [[ $# -ge 2 ]] || usage
      runs="$2"
      shift 2
      ;;
    *) usage ;;
  esac
done
[[ "$runs" =~ ^[1-9][0-9]*$ ]] || usage
readonly RUNS="$runs"

command -v perl >/dev/null || die "perl is required for the clock"
perl -MTime::HiRes=time -e 1 2>/dev/null || die "perl's Time::HiRes module is required for the clock"

if [[ -z "$bin_dir" ]]; then
  log "building the release binaries"
  (cd "$ROOT" && cargo build --release -p noetaxis-daemon -p noetaxis-cli) ||
    die "cargo build --release failed; see the compiler output above"
  bin_dir="${ROOT}/target/release"
fi
[[ -d "$bin_dir" ]] || die "no such directory: ${bin_dir}"
bin_dir="$(cd "$bin_dir" && pwd)"
readonly DAEMON="${bin_dir}/noetaxisd"
readonly CLIENT="${bin_dir}/noetaxis"
[[ -x "$DAEMON" ]] || die "no executable noetaxisd in ${bin_dir}"
[[ -x "$CLIENT" ]] || die "no executable noetaxis in ${bin_dir}"
[[ -f "$SOURCE_PATH" ]] || die "missing fixture ${SOURCE_PATH}"

mkdir -p "$OUT_DIR"
SCRATCH="$(mktemp -d "${OUT_DIR}/run.XXXXXX")"
readonly SCRATCH
readonly FIFO="${SCRATCH}/stdout.fifo"
readonly CLOCK_IN="${SCRATCH}/clock-in.fifo"
readonly CLOCK_OUT="${SCRATCH}/clock-out.fifo"

# The PID of the daemon this script runs, empty when none runs.
daemon_pid=""
# The PID of the clock process, empty when none runs.
clock_pid=""
# The latest reading of the clock, in microseconds.
clock_us=0
# The clock reading taken right before the latest daemon was spawned, in microseconds.
spawned_us=0

# Stops the running daemon, if any: SIGTERM, then a wait on its PID.
stop_daemon() {
  if [[ -n "$daemon_pid" ]]; then
    kill -TERM "$daemon_pid" 2>/dev/null || true
    wait "$daemon_pid" 2>/dev/null || true
    daemon_pid=""
    exec 3<&-
  fi
}

stop_clock() {
  if [[ -n "$clock_pid" ]]; then
    exec 4>&- 5<&-
    kill -TERM "$clock_pid" 2>/dev/null || true
    wait "$clock_pid" 2>/dev/null || true
    clock_pid=""
  fi
}

cleanup() {
  stop_daemon
  stop_clock
  rm -rf "$SCRATCH"
  rmdir "$OUT_DIR" 2>/dev/null || true
}
trap cleanup EXIT
# Without a trap of its own, the SIGPIPE of a closed stdout, as in `| head -1`, ends the
# script and leaves the scratch directory behind.
trap 'exit 130' INT
trap 'exit 141' PIPE
trap 'exit 143' TERM

# Starts the clock: one Perl process that answers each line written to file
# descriptor 4 with the time in microseconds on file descriptor 5, so a reading
# costs a pipe round trip rather than the start of a process.
start_clock() {
  mkfifo "$CLOCK_IN" "$CLOCK_OUT"
  perl -MTime::HiRes=time -e '$| = 1; while (<STDIN>) { printf "%d\n", time * 1000000 }' \
    <"$CLOCK_IN" >"$CLOCK_OUT" &
  clock_pid=$!
  exec 4>"$CLOCK_IN" 5<"$CLOCK_OUT"
}

# Reads the clock into clock_us, in the current shell.
read_clock() {
  printf '\n' >&4
  IFS= read -r clock_us <&5 || die "the clock stopped"
}

# Prints the median of its integer arguments, rounded down.
median() {
  local sorted=() value count middle
  while IFS= read -r value; do
    sorted+=("$value")
  done < <(printf '%s\n' "$@" | sort -n)
  count=${#sorted[@]}
  middle=$((count / 2))
  if ((count % 2 == 1)); then
    printf '%d\n' "${sorted[$middle]}"
  else
    printf '%d\n' $(((sorted[middle - 1] + sorted[middle]) / 2))
  fi
}

# Prints a microsecond count as milliseconds with two decimals, keeping its sign.
as_ms() {
  local us="$1" sign=""
  if ((us < 0)); then
    sign="-"
    us=$((-us))
  fi
  printf '%s%d.%02d' "$sign" $((us / 1000)) $(((us % 1000) / 10))
}

# Starts a daemon on the new state directory $1 and returns once it printed its
# readiness line, setting daemon_pid, and spawned_us to the clock reading taken right
# before the spawn, after this function's own setup. The daemon's stdout stays open
# on file descriptor 3.
start_daemon() {
  local state_dir="$1" line
  rm -f "$FIFO"
  mkfifo "$FIFO"
  read_clock
  spawned_us=$clock_us
  "$DAEMON" run --listen 127.0.0.1:0 --secret-backend file --state-dir "$state_dir" \
    </dev/null >"$FIFO" 2>>"${SCRATCH}/noetaxisd.log" 4>&- 5<&- &
  daemon_pid=$!
  exec 3<"$FIFO"
  while true; do
    if ! IFS= read -r -t "$READY_TIMEOUT_SECONDS" line <&3; then
      cat "${SCRATCH}/noetaxisd.log" >&2 || true
      die "noetaxisd stopped or timed out before its readiness line"
    fi
    [[ "$line" == "$READY_PREFIX"* ]] && return 0
  done
}

# Runs a client command on the daemon's state directory.
client() {
  "$CLIENT" daemon --state-dir "$STATE_DIR" "$@"
}

# Prints the ID of the `ok <ID> seq=<N>` line of a client's output, which a
# mutating command prints after its `idempotency-key <KEY>` line.
ok_id() {
  local line
  while IFS= read -r line; do
    if [[ "$line" =~ ^ok\ ([^ ]+)\ seq= ]]; then
      printf '%s\n' "${BASH_REMATCH[1]}"
      return 0
    fi
  done <<<"$1"
  die "no ok line in the client output: $1"
}

# Runs the prepared SQL block as a query, waits for it to complete by reading its
# state, and prints the page of its artifact.
protocol_query() {
  local query_id shown deadline
  query_id="$(ok_id "$(client query run "$BLOCK_ID")")"
  deadline=$((SECONDS + QUERY_TIMEOUT_SECONDS))
  while true; do
    shown="$(client query show "$query_id")"
    case "$shown" in
      "query ${query_id} completed "*) break ;;
      "query ${query_id} queued "* | "query ${query_id} running "*) ;;
      *) die "the query did not complete: ${shown}" ;;
    esac
    ((SECONDS < deadline)) || die "the query did not complete in ${QUERY_TIMEOUT_SECONDS} s"
  done
  [[ "$shown" =~ \ artifact=([^ ]+) ]] || die "no artifact in: ${shown}"
  client artifact page "${BASH_REMATCH[1]}"
}

cli_query() {
  "$CLIENT" query "$SOURCE_PATH" "$QUERY_SQL"
}

log "${RUNS} runs per median, binaries in ${bin_dir}"
start_clock

# The clock overhead.
clock=()
for _ in $(seq 1 "$RUNS"); do
  read_clock
  started=$clock_us
  read_clock
  ended=$clock_us
  clock+=($((ended - started)))
done

# Measurements 1 and 2: startup time to ready and idle resident memory.
startup=()
rss=()
for number in $(seq 1 "$RUNS"); do
  start_daemon "${SCRATCH}/start-${number}"
  read_clock
  ended=$clock_us
  startup+=($((ended - spawned_us)))
  resident="$(ps -o rss= -p "$daemon_pid" | tr -d ' ')"
  [[ "$resident" =~ ^[0-9]+$ ]] || die "ps printed no resident size for ${daemon_pid}"
  rss+=("$resident")
  stop_daemon
done

# Measurement 3: release binary size of noetaxisd.
size="$(wc -c <"$DAEMON" | tr -d ' ')"

# Measurement 4: query latency through the protocol beside the CLI.
STATE_DIR="${SCRATCH}/query-state"
readonly STATE_DIR
start_daemon "$STATE_DIR"
WORKSPACE_ID="$(ok_id "$(client workspace create perf-baseline)")"
SESSION_ID="$(ok_id "$(client session create "$WORKSPACE_ID")")"
SOURCE_ID="$(ok_id "$(client source register "$WORKSPACE_ID" sample "$SOURCE_PATH")")"
BLOCK_ID="$(ok_id "$(client block create-sql --source "$SOURCE_ID" --sql "$QUERY_SQL" "$SESSION_ID")")"
readonly WORKSPACE_ID SESSION_ID SOURCE_ID BLOCK_ID

# Both paths must print the same rows, so they do the same work.
through_protocol="$(protocol_query)"
through_cli="$(cli_query)"
[[ "$through_protocol" == "$through_cli" ]] ||
  die "the protocol and the CLI printed different rows:"$'\n'"${through_protocol}"$'\n'"${through_cli}"

protocol=()
cli=()
for _ in $(seq 1 "$RUNS"); do
  read_clock
  started=$clock_us
  protocol_query >/dev/null
  read_clock
  ended=$clock_us
  protocol+=($((ended - started)))
  read_clock
  started=$clock_us
  cli_query >/dev/null
  read_clock
  ended=$clock_us
  cli+=($((ended - started)))
done
stop_daemon

protocol_median="$(median "${protocol[@]}")"
cli_median="$(median "${cli[@]}")"

printf 'startup time to ready: %s ms (median of %d starts)\n' \
  "$(as_ms "$(median "${startup[@]}")")" "$RUNS"
printf 'idle resident memory: %d KiB (median of %d starts)\n' "$(median "${rss[@]}")" "$RUNS"
printf 'release binary size of noetaxisd: %d bytes\n' "$size"
printf 'query latency through the protocol: %s ms (median of %d runs)\n' \
  "$(as_ms "$protocol_median")" "$RUNS"
printf 'query latency through the CLI: %s ms (median of %d runs)\n' \
  "$(as_ms "$cli_median")" "$RUNS"
printf 'protocol minus CLI latency: %s ms (difference of the medians of %d runs)\n' \
  "$(as_ms $((protocol_median - cli_median)))" "$RUNS"
printf 'clock overhead: %s ms (median of %d readings)\n' \
  "$(as_ms "$(median "${clock[@]}")")" "$RUNS"
