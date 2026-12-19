#!/usr/bin/env bash
# Runs the tests that start a real noetaxisd many times at once, to expose flakiness
# under CPU contention.
#
# Usage:
#   bash scripts/daemon-stress.sh [RUNS]                                    RUNS concurrent runs, default 10
#   bash scripts/postgres-fixture.sh run bash scripts/daemon-stress.sh 10   the same with the PostgreSQL tests
#
# It builds once with `cargo test --workspace --no-run`, which also builds the sibling
# noetaxisd binary the CLI tests drive and the example fake_claude of noetaxis-daemon,
# the fake Claude Code the Agent block tests run, and lists the test executables from
# that build.
# Each run then executes every test executable of noetaxis-daemon (its unit tests and
# every file of crates/noetaxis-daemon/tests, discovery_reads.rs, approvals.rs,
# approvals_remote.rs, approval_policy.rs, the terminal block tests terminals.rs,
# terminals_remote.rs and terminals_recovery.rs, and the Agent block tests agents.rs,
# agents_recovery.rs, agent_replay.rs and agent_fixture.rs included) and every
# `daemon_*` test file of noetaxis-cli, one after the other from the package
# directory, as `cargo test -p` does, and RUNS runs go at the same time.
# The `daemon_*` selection takes the MCP, approval, terminal and agent tests with no
# change here: daemon_mcp.rs, daemon_mcp_query.rs, daemon_mcp_remote.rs,
# daemon_mcp_correction.rs, daemon_mcp_docs.rs and daemon_mcp_marker.rs, each of which
# starts a noetaxisd and launches the built `noetaxis mcp` as a child process,
# daemon_approval.rs, which answers approvals with the built `noetaxis daemon`,
# daemon_terminal.rs, which drives terminal blocks with `noetaxis daemon terminal`, and
# daemon_agent.rs, daemon_agent_permissions.rs and daemon_agent_marker.rs, which run
# Agent blocks on the fake Claude Code, whose turns launch the built `noetaxis mcp`.
# mcp_boundary.rs starts no daemon and is not selected.
# The executables run directly rather than through RUNS `cargo test` commands:
# `cargo test -p noetaxis-cli` resolves the features of its dependencies without the
# daemon's, so it builds another libduckdb-sys unit and other test executables than the
# workspace build, and the executables of one build are what every run should share.
# A run keeps going after a failing executable, so its output shows every failure.
#
# The PostgreSQL variables NOETAXIS_TEST_POSTGRES_URL and NOETAXIS_TEST_POSTGRES_CA
# are inherited: under the fixture command above the PostgreSQL tests run, and
# without them they skip (or fail, when CI is set, as everywhere else).
# Each run writes its output to target/tmp/daemon-stress/run-<N>.log, which is removed
# when the run passes and printed when it fails.
# The script prints one line per run and exits non-zero if any run failed.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly ROOT
readonly OUT_DIR="${ROOT}/target/tmp/daemon-stress"
readonly DAEMON_PACKAGE="noetaxis-daemon"
readonly CLI_PACKAGE="noetaxis-cli"

log() {
  printf 'daemon-stress: %s\n' "$*" >&2
}

die() {
  log "$*"
  exit 1
}

usage() {
  cat >&2 <<'EOF'
usage: bash scripts/daemon-stress.sh [RUNS]

  RUNS  how many runs of the daemon-starting tests go at the same time (default 10)
EOF
  exit 2
}

[[ $# -le 1 ]] || usage
readonly RUNS="${1:-10}"
[[ "$RUNS" =~ ^[1-9][0-9]*$ ]] || usage

# The test executables to run, as "<package directory> <executable>" lines.
executables=()

# The fields of a cargo compiler-artifact message the build reads. A test executable
# is an artifact whose profile has "test":true and whose "executable" is set; the
# "target" and "profile" objects hold no nested object, so [^}]* stays inside them.
readonly ARTIFACT_PREFIX='{"reason":"compiler-artifact"'
readonly TEST_PROFILE_RE='"profile":\{[^}]*"test":true\}'
readonly MANIFEST_RE='"manifest_path":"([^"]*)"'
readonly KIND_RE='"target":\{"kind":\["([^"]*)"'
readonly NAME_RE='"target":\{[^}]*"name":"([^"]*)"'
readonly EXECUTABLE_RE='"executable":"([^"]*)"'

# Builds every test executable of the workspace once and keeps those of the daemon
# package and the CLI's daemon_* test files.
# Cargo prints one JSON object per line; the fields are matched with bash regular
# expressions, so the script needs nothing beyond bash and cargo.
build() {
  local listing line manifest package_dir name kind executable
  listing="${OUT_DIR}/build.json"
  log "building the workspace test executables"
  if ! (cd "$ROOT" && cargo test --workspace --no-run --message-format=json >"$listing"); then
    die "cargo test --workspace --no-run failed; see the compiler output above"
  fi
  while IFS= read -r line; do
    [[ "$line" == "$ARTIFACT_PREFIX"* ]] || continue
    [[ "$line" =~ $TEST_PROFILE_RE ]] || continue
    [[ "$line" =~ $EXECUTABLE_RE ]] || continue
    executable="${BASH_REMATCH[1]}"
    [[ "$line" =~ $MANIFEST_RE ]] || die "no manifest_path in: ${line}"
    manifest="${BASH_REMATCH[1]}"
    [[ "$line" =~ $KIND_RE ]] || die "no target kind in: ${line}"
    kind="${BASH_REMATCH[1]}"
    [[ "$line" =~ $NAME_RE ]] || die "no target name in: ${line}"
    name="${BASH_REMATCH[1]}"
    package_dir="$(dirname "$manifest")"
    case "$(basename "$package_dir")" in
      "$DAEMON_PACKAGE") ;;
      "$CLI_PACKAGE")
        [[ "$kind" == "test" && "$name" == daemon_* ]] || continue
        ;;
      *) continue ;;
    esac
    executables+=("${package_dir} ${executable}")
  done <"$listing"
  rm -f "$listing"
  [[ ${#executables[@]} -gt 0 ]] || die "the build listed no daemon test executable"
  log "${#executables[@]} test executables per run"
}

# Runs every listed executable once, writing their output to the run's log.
# Exits non-zero if any of them failed, after running all of them.
run_once() {
  local number="$1" entry package_dir executable failed=()
  local output="${OUT_DIR}/run-${number}.log"
  : >"$output"
  for entry in "${executables[@]}"; do
    package_dir="${entry%% *}"
    executable="${entry#* }"
    printf '==> %s\n' "$executable" >>"$output"
    if ! (cd "$package_dir" && "$executable") >>"$output" 2>&1; then
      failed+=("$(basename "$executable")")
    fi
  done
  if [[ ${#failed[@]} -gt 0 ]]; then
    printf 'failed executables: %s\n' "${failed[*]}" >>"$output"
    return 1
  fi
}

mkdir -p "$OUT_DIR"
build

log "starting ${RUNS} concurrent runs"
started=$SECONDS
pids=()
for number in $(seq 1 "$RUNS"); do
  run_once "$number" &
  pids+=("$!")
done

failures=0
for index in "${!pids[@]}"; do
  number=$((index + 1))
  output="${OUT_DIR}/run-${number}.log"
  if wait "${pids[$index]}"; then
    printf 'run %d: ok\n' "$number"
    rm -f "$output"
  else
    printf 'run %d: FAILED (%s)\n' "$number" "$(tail -n 1 "$output")"
    failures=$((failures + 1))
  fi
done

for number in $(seq 1 "$RUNS"); do
  output="${OUT_DIR}/run-${number}.log"
  [[ -f "$output" ]] || continue
  printf '\n===== output of run %d (%s) =====\n' "$number" "$output"
  cat "$output"
done

log "${RUNS} runs in $((SECONDS - started)) s, ${failures} failed"
if [[ $failures -gt 0 ]]; then
  exit 1
fi
rmdir "$OUT_DIR" 2>/dev/null || true
