#!/usr/bin/env bash
# Takes the Phase 4 and Phase 5 performance baselines of noetaxisd and its client and
# prints one labeled line per measured value: the seven lines of Phase 4 first, then
# the six of Phase 5.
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
# Phase 5 adds, with the same clock:
#   5. query latency through the MCP tool: on the same daemon, workspace, session,
#      source and SQL as measurement 4, one `noetaxis mcp --state-dir <DIR>
#      --workspace <ID> --session <ID>` child, driven over a pair of FIFOs with
#      newline-delimited JSON-RPC, is started and answers `initialize` and
#      `notifications/initialized` once, outside every timed interval, as an agent
#      keeps its MCP server running; a run is the time from writing one `tools/call`
#      of execute_query, with an idempotency key of its own, to reading its response
#      line, timed in the same loop as the protocol and CLI runs; the median of N
#      runs. Before timing, the script checks that the artifact of the tool's query
#      pages the same rows as the CLI prints;
#   6. terminal echo latency: a terminal block runs `/bin/sh -c '/bin/stty raw -echo
#      && printf ... && exec /bin/cat'`, so the echo is the bytes cat writes back,
#      and one `noetaxis daemon terminal attach --read-only <ID>` child, its stdin
#      /dev/null and its stdout a FIFO (it sends no keystroke without a terminal),
#      follows it; a run is the time from right before
#      `noetaxis daemon terminal input --escapes <ID> '<echo-N>\n'`, one new client
#      process, to reading the line of the attach stream that holds `<echo-N>`; the
#      median of N runs, after one untimed run;
#   7. terminal snapshot size and time: a terminal block of 50 rows and 200 columns
#      runs `/bin/sh -c` with a printf loop that switches to the alternate screen and
#      draws every cell of every row, each row in a foreground color, then execs
#      /bin/cat; once the screen is drawn, the size is `wc -c` of the output of
#      `noetaxis daemon terminal snapshot --styles <ID>`, and the time is that of the
#      same command, one new client process, the median of N runs;
#   8. idle resident memory with one terminal and one Agent block: N daemons, each
#      started as in measurement 1 with `--claude-code <STAND_IN>` on a new state
#      directory, each given a workspace, a session, a terminal block running
#      /bin/cat and an Agent block whose first turn the stand-in completes; once the
#      block is idle, `ps -o rss= -p <PID>` of the daemon, the median of the N values.
#      The stand-in is a /bin/sh script the script writes into its scratch directory:
#      it reads the user message to the end of its stdin and writes Claude Code's
#      `system` init, one `assistant` text and a successful `result` line, so no
#      model is called and no Claude Code is needed;
#   9. release binary size of noetaxis: `wc -c` of the binary.
#
# The clock is Perl's Time::HiRes (`perl -MTime::HiRes=time`), in microseconds, which
# the base system of macOS and of most Linux distributions ships. One Perl process
# answers every reading over a pair of FIFOs, so a reading costs a pipe round trip,
# well under a millisecond, rather than the start of a process.
# The script needs bash 3.2 or later, perl with Time::HiRes, mkfifo, mktemp, ps, sort
# and wc, and no Docker.
# A trap stops the attach and MCP children and the daemon it started (SIGTERM, then a
# wait on each PID; a stopping daemon kills the processes of its terminal blocks) and
# the clock process, and removes the scratch directory on every exit path, so it
# leaves no noetaxisd of its own and no file outside target/ (and nothing in the
# --bin-dir directory).
# No measured value makes it fail: it exits non-zero only when a step cannot run.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly ROOT
readonly OUT_DIR="${ROOT}/target/tmp/perf-baseline"
readonly SOURCE_PATH="${ROOT}/crates/noetaxis-core/tests/fixtures/sample.db"
readonly QUERY_SQL='SELECT "Customer ID", email FROM Customers ORDER BY "Customer ID"'
# The SQL as a JSON string; it holds no backslash or control character, so escaping
# its quotes is enough.
readonly QUERY_SQL_JSON="\"${QUERY_SQL//\"/\\\"}\""
readonly READY_PREFIX="noetaxisd ready "
readonly READY_TIMEOUT_SECONDS=60
readonly QUERY_TIMEOUT_SECONDS=60
# How long the script waits for an MCP response, an echo, a drawn screen or the end
# of an Agent turn before it gives up.
readonly WAIT_TIMEOUT_SECONDS=60
readonly DEFAULT_RUNS=10
# The size of the full-screen terminal whose snapshot is measured.
readonly SNAPSHOT_ROWS=50
readonly SNAPSHOT_COLS=200
# The line the echo terminal prints once its pseudo-terminal is raw and unechoed.
readonly ECHO_READY="perf-baseline-echo-ready"
# The Claude Code session ID the stand-in reports.
readonly STAND_IN_SESSION="5d1c7a3e-2b4f-4e6a-9c8d-7f0e1a2b3c4d"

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
readonly MCP_IN="${SCRATCH}/mcp-in.fifo"
readonly MCP_OUT="${SCRATCH}/mcp-out.fifo"
readonly ATTACH_FIFO="${SCRATCH}/attach.fifo"
readonly STAND_IN="${SCRATCH}/claude-stand-in"

# File descriptors: 3 reads the running daemon's stdout, 4 and 5 talk to the clock,
# 6 and 7 to the MCP server child, and 8 reads the attach child's stdout.

# The PID of the daemon this script runs, empty when none runs.
daemon_pid=""
# The PID of the clock process, empty when none runs.
clock_pid=""
# The PID of the `noetaxis mcp` child, empty when none runs.
mcp_pid=""
# The ID of the latest JSON-RPC request sent to the MCP server.
mcp_request=0
# The response line of the latest JSON-RPC request.
mcp_response=""
# The PID of the `noetaxis daemon terminal attach` child, empty when none runs.
attach_pid=""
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

# Stops the MCP server child, if any: SIGTERM, then a wait on its PID.
stop_mcp() {
  if [[ -n "$mcp_pid" ]]; then
    kill -TERM "$mcp_pid" 2>/dev/null || true
    wait "$mcp_pid" 2>/dev/null || true
    mcp_pid=""
    exec 6>&- 7<&-
  fi
}

# Stops the attach child, if any: SIGTERM, then a wait on its PID.
stop_attach() {
  if [[ -n "$attach_pid" ]]; then
    kill -TERM "$attach_pid" 2>/dev/null || true
    wait "$attach_pid" 2>/dev/null || true
    attach_pid=""
    exec 8<&-
  fi
}

cleanup() {
  stop_attach
  stop_mcp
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

# Starts a daemon on the new state directory $1, with the further arguments of
# `noetaxisd run` that follow it, and returns once it printed its readiness line,
# setting daemon_pid, and spawned_us to the clock reading taken right before the
# spawn, after this function's own setup. The daemon's stdout stays open on file
# descriptor 3.
start_daemon() {
  local state_dir="$1" line
  shift
  rm -f "$FIFO"
  mkfifo "$FIFO"
  read_clock
  spawned_us=$clock_us
  "$DAEMON" run --listen 127.0.0.1:0 --secret-backend file --state-dir "$state_dir" "$@" \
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
  client_in "$STATE_DIR" "$@"
}

# Runs a client command on the state directory $1.
client_in() {
  local state_dir="$1"
  shift
  "$CLIENT" daemon --state-dir "$state_dir" "$@"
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

# Starts `noetaxis mcp` on the daemon's state directory, bound to the prepared
# workspace and session, with its stdin on file descriptor 6 and its stdout on 7, and
# returns once it answered `initialize` and was sent `notifications/initialized`.
start_mcp() {
  mkfifo "$MCP_IN" "$MCP_OUT"
  "$CLIENT" mcp --state-dir "$STATE_DIR" --workspace "$WORKSPACE_ID" --session "$SESSION_ID" \
    <"$MCP_IN" >"$MCP_OUT" 2>>"${SCRATCH}/noetaxis-mcp.log" 3<&- 4>&- 5<&- 8<&- &
  mcp_pid=$!
  exec 6>"$MCP_IN" 7<"$MCP_OUT"
  mcp_call initialize \
    '{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"perf-baseline","version":"1"}}'
  [[ "$mcp_response" == *'"result":'* ]] || die "the MCP server refused initialize: ${mcp_response}"
  printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' >&6
}

# Sends the MCP server the JSON-RPC request of the method $1 with the params $2, a
# JSON object, and sets mcp_response to its response line, skipping every other line.
mcp_call() {
  local line
  mcp_request=$((mcp_request + 1))
  printf '{"jsonrpc":"2.0","id":%d,"method":"%s","params":%s}\n' "$mcp_request" "$1" "$2" >&6
  while true; do
    if ! IFS= read -r -t "$WAIT_TIMEOUT_SECONDS" line <&7; then
      cat "${SCRATCH}/noetaxis-mcp.log" >&2 || true
      die "the MCP server stopped or did not answer request ${mcp_request} in ${WAIT_TIMEOUT_SECONDS} s"
    fi
    if [[ "$line" == "{\"jsonrpc\":\"2.0\",\"id\":${mcp_request},"* ]]; then
      mcp_response="$line"
      return 0
    fi
  done
}

# Runs the prepared SQL on the prepared source with the execute_query tool, with an
# idempotency key of its own, and fails unless the tool answered without an error.
mcp_query() {
  mcp_call tools/call "$(printf \
    '{"name":"execute_query","arguments":{"source_id":"%s","statement":%s,"idempotency_key":"perf-baseline-%d"}}' \
    "$SOURCE_ID" "$QUERY_SQL_JSON" $((mcp_request + 1)))"
  [[ "$mcp_response" == *'"isError":false'* ]] || die "execute_query failed: ${mcp_response}"
}

# Starts `noetaxis daemon terminal attach --read-only` on the terminal $1, its stdin
# /dev/null, its stdout read on file descriptor 8.
start_attach() {
  mkfifo "$ATTACH_FIFO"
  "$CLIENT" daemon --state-dir "$STATE_DIR" terminal attach --read-only "$1" \
    </dev/null >"$ATTACH_FIFO" 2>>"${SCRATCH}/noetaxis-attach.log" 3<&- 4>&- 5<&- 6>&- 7<&- &
  attach_pid=$!
  exec 8<"$ATTACH_FIFO"
}

# Types the text $1 and a line feed into the echo terminal and returns once a line of
# the attach stream holds $1.
echo_line() {
  local line
  client terminal input --escapes "$ECHO_ID" "$1"'\n' >/dev/null
  while true; do
    if ! IFS= read -r -t "$WAIT_TIMEOUT_SECONDS" line <&8; then
      cat "${SCRATCH}/noetaxis-attach.log" >&2 || true
      die "the attach stream ended or did not show ${1} in ${WAIT_TIMEOUT_SECONDS} s"
    fi
    [[ "$line" == *"$1"* ]] && return 0
  done
}

# Returns once the snapshot of the terminal $1 on the state directory $2, without its
# trailing empty rows, ends with the row $3.
wait_for_screen() {
  local shown deadline
  deadline=$((SECONDS + WAIT_TIMEOUT_SECONDS))
  while true; do
    # The command substitution drops the trailing line feeds of the empty rows.
    shown="$(client_in "$2" terminal snapshot "$1")"
    [[ "$shown" == *$'\n'"$3" ]] && return 0
    ((SECONDS < deadline)) ||
      die "the screen of ${1} did not show what was expected in ${WAIT_TIMEOUT_SECONDS} s:"$'\n'"${shown}"
  done
}

# Returns once the Agent block $1 on the state directory $2 is idle after its turn.
wait_for_idle_agent() {
  local shown deadline
  deadline=$((SECONDS + WAIT_TIMEOUT_SECONDS))
  while true; do
    shown="$(client_in "$2" agent show "$1")"
    case "$shown" in
      "agent ${1} state=idle "*) return 0 ;;
      "agent ${1} state=running "*) ;;
      *) die "the Agent block's turn did not complete: ${shown}" ;;
    esac
    ((SECONDS < deadline)) || die "the Agent block's turn did not end in ${WAIT_TIMEOUT_SECONDS} s"
  done
}

# Writes the Claude Code stand-in: a /bin/sh script that reads the user message to
# the end of its stdin, which the daemon closes after writing it, and writes the
# stream-json lines of a successful turn, so an Agent turn calls no model.
write_stand_in() {
  cat >"$STAND_IN" <<EOF
#!/bin/sh
# The Claude Code stand-in of scripts/perf-baseline.sh.
/bin/cat >/dev/null
printf '%s\n' '{"type":"system","subtype":"init","session_id":"${STAND_IN_SESSION}","cwd":"/","tools":[],"mcp_servers":[],"model":"perf-baseline-stand-in","permissionMode":"default"}'
printf '%s\n' '{"type":"assistant","session_id":"${STAND_IN_SESSION}","parent_tool_use_id":null,"message":{"id":"msg_perf_baseline","role":"assistant","model":"perf-baseline-stand-in","content":[{"type":"text","text":"stand-in"}],"usage":{"input_tokens":1,"output_tokens":1}}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"duration_ms":0,"num_turns":1,"result":"stand-in","session_id":"${STAND_IN_SESSION}","total_cost_usd":0}'
EOF
  chmod 700 "$STAND_IN"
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

# Measurement 4: query latency through the protocol beside the CLI, and measurement 5:
# through the MCP tool, on the same daemon, source and SQL.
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

# The MCP server starts and is initialized once, outside every timed interval, and the
# artifact of its query must page the rows the CLI prints.
start_mcp
mcp_query
artifact_pattern='"artifact_id":"(art_[0-9a-z]+)"'
[[ "$mcp_response" =~ $artifact_pattern ]] || die "no artifact in: ${mcp_response}"
through_mcp="$(client artifact page "${BASH_REMATCH[1]}")"
[[ "$through_mcp" == "$through_cli" ]] ||
  die "the MCP tool's artifact and the CLI printed different rows:"$'\n'"${through_mcp}"$'\n'"${through_cli}"

protocol=()
cli=()
mcp=()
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
  read_clock
  started=$clock_us
  mcp_query
  read_clock
  ended=$clock_us
  mcp+=($((ended - started)))
done
stop_mcp

# Measurement 6: terminal echo latency.
ECHO_ID="$(ok_id "$(client terminal create "$SESSION_ID" -- /bin/sh -c \
  "/bin/stty raw -echo && printf '%s\\n' ${ECHO_READY} && exec /bin/cat")")"
readonly ECHO_ID
wait_for_screen "$ECHO_ID" "$STATE_DIR" "$ECHO_READY"
start_attach "$ECHO_ID"
echo_line "<echo-0>"
echo=()
for number in $(seq 1 "$RUNS"); do
  read_clock
  started=$clock_us
  echo_line "<echo-${number}>"
  read_clock
  ended=$clock_us
  echo+=($((ended - started)))
done
stop_attach

# Measurement 7: snapshot size and time of a full-screen terminal.
snapshot_line=""
while ((${#snapshot_line} < SNAPSHOT_COLS)); do
  snapshot_line+="0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"
done
snapshot_line="${snapshot_line:0:SNAPSHOT_COLS}"
# The script the terminal's /bin/sh runs, with the rows as $1 and the text of each as
# $2: the alternate screen, every row drawn from its first column in a color of its
# own, then cat, which keeps the terminal running and writes nothing. The single
# quotes keep $1, $2 and $row for that shell.
draw='printf "\033[?1049h\033[H\033[2J"; row=1; while [ "$row" -le "$1" ]; do printf "\033[%d;1H\033[3%dm%s" "$row" $((row % 8)) "$2"; row=$((row + 1)); done; printf "\033[0m"; exec /bin/cat'
SNAPSHOT_ID="$(ok_id "$(client terminal create --rows "$SNAPSHOT_ROWS" --cols "$SNAPSHOT_COLS" \
  "$SESSION_ID" -- /bin/sh -c "$draw" sh "$SNAPSHOT_ROWS" "$snapshot_line")")"
readonly SNAPSHOT_ID
wait_for_screen "$SNAPSHOT_ID" "$STATE_DIR" "$snapshot_line"
snapshot_screen="$(client terminal snapshot "$SNAPSHOT_ID")"
[[ "$snapshot_screen" == "screen ${SNAPSHOT_ID} state=running "*" alternate=true "* ]] ||
  die "the full-screen terminal is not on its alternate screen:"$'\n'"${snapshot_screen}"
snapshot_size="$(client terminal snapshot --styles "$SNAPSHOT_ID" | wc -c | tr -d ' ')"
snapshot=()
for _ in $(seq 1 "$RUNS"); do
  read_clock
  started=$clock_us
  client terminal snapshot --styles "$SNAPSHOT_ID" >/dev/null
  read_clock
  ended=$clock_us
  snapshot+=($((ended - started)))
done
stop_daemon

protocol_median="$(median "${protocol[@]}")"
cli_median="$(median "${cli[@]}")"

# Measurement 8: idle resident memory with one terminal and one Agent block.
write_stand_in
agent_rss=()
for number in $(seq 1 "$RUNS"); do
  agent_state="${SCRATCH}/agent-${number}"
  start_daemon "$agent_state" --claude-code "$STAND_IN"
  agent_workspace="$(ok_id "$(client_in "$agent_state" workspace create perf-baseline-agent)")"
  agent_session="$(ok_id "$(client_in "$agent_state" session create "$agent_workspace")")"
  ok_id "$(client_in "$agent_state" terminal create "$agent_session" -- /bin/cat)" >/dev/null
  agent_block="$(ok_id "$(client_in "$agent_state" agent create --message perf-baseline "$agent_session")")"
  wait_for_idle_agent "$agent_block" "$agent_state"
  resident="$(ps -o rss= -p "$daemon_pid" | tr -d ' ')"
  [[ "$resident" =~ ^[0-9]+$ ]] || die "ps printed no resident size for ${daemon_pid}"
  agent_rss+=("$resident")
  stop_daemon
done

# Measurement 9: release binary size of noetaxis.
client_size="$(wc -c <"$CLIENT" | tr -d ' ')"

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
printf 'query latency through the MCP tool: %s ms (median of %d runs, server started once)\n' \
  "$(as_ms "$(median "${mcp[@]}")")" "$RUNS"
printf 'terminal echo latency: %s ms (median of %d runs)\n' \
  "$(as_ms "$(median "${echo[@]}")")" "$RUNS"
printf 'terminal snapshot size: %d bytes (%dx%d alternate screen, every cell drawn, --styles)\n' \
  "$snapshot_size" "$SNAPSHOT_ROWS" "$SNAPSHOT_COLS"
printf 'terminal snapshot time: %s ms (median of %d runs)\n' \
  "$(as_ms "$(median "${snapshot[@]}")")" "$RUNS"
printf 'idle resident memory with one terminal and one Agent block: %d KiB (median of %d starts, Claude Code stand-in)\n' \
  "$(median "${agent_rss[@]}")" "$RUNS"
printf 'release binary size of noetaxis: %d bytes\n' "$client_size"
