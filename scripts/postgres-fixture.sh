#!/usr/bin/env bash
# The PostgreSQL server the `postgres` feature tests of noetaxis-core run against.
#
# Usage:
#   bash scripts/postgres-fixture.sh start              start (or reuse) the fixture server with TLS on
#   bash scripts/postgres-fixture.sh enable-tls <name>  enable TLS on a running postgres:18.7 container
#   bash scripts/postgres-fixture.sh env                print the test variables as export lines
#   bash scripts/postgres-fixture.sh run <command...>   start, then run the command with the test variables set
#   bash scripts/postgres-fixture.sh stop               remove the fixture server
#
# The server is the pinned image postgres:18.7, published on 127.0.0.1 only, on port
# NOETAXIS_PG_PORT (default 54329), so it works while another server holds 5432.
# The script only ever starts, reuses or removes the container named
# noetaxis-postgres-fixture that carries the label noetaxis.fixture=1.
# TLS material is generated with openssl inside the container; the host needs only
# docker and bash. The test certificate authority is copied to
# target/postgres-fixture/ca.crt in this checkout.
# The password below is a test-only literal for a throwaway local server.

set -euo pipefail

readonly IMAGE="postgres:18.7"
readonly CONTAINER="noetaxis-postgres-fixture"
readonly LABEL_KEY="noetaxis.fixture"
readonly LABEL="${LABEL_KEY}=1"
readonly PASSWORD="noetaxis-fixture-password"
readonly DATABASE="noetaxis_test"
readonly PORT="${NOETAXIS_PG_PORT:-54329}"
# Where the certificate authority and the server certificate live inside the container.
readonly TLS_DIR="/var/lib/postgresql/noetaxis-tls"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly ROOT
readonly CA_DIR="${ROOT}/target/postgres-fixture"
readonly CA_FILE="${CA_DIR}/ca.crt"

log() {
  printf 'postgres-fixture: %s\n' "$*" >&2
}

die() {
  log "$*"
  exit 1
}

usage() {
  cat >&2 <<'EOF'
usage: bash scripts/postgres-fixture.sh <command>

  start              start (or reuse) the fixture server and enable TLS on it
  enable-tls <name>  enable TLS on a running postgres:18.7 container and copy its CA
  env                print export lines for NOETAXIS_TEST_POSTGRES_URL and NOETAXIS_TEST_POSTGRES_CA
  run <command...>   start, then run the command with both variables exported
  stop               remove the fixture server (only the container this script created)
EOF
  exit 2
}

# Prints "missing", "foreign" (our name without our label), "running" or "stopped".
container_state() {
  local label running
  if ! label="$(docker inspect --type container \
    --format "{{ index .Config.Labels \"${LABEL_KEY}\" }}" "$CONTAINER" 2>/dev/null)"; then
    echo missing
    return
  fi
  if [[ "$label" != "1" ]]; then
    echo foreign
    return
  fi
  running="$(docker inspect --type container --format '{{ .State.Running }}' "$CONTAINER")"
  if [[ "$running" == "true" ]]; then
    echo running
  else
    echo stopped
  fi
}

refuse_foreign() {
  die "a container named ${CONTAINER} exists without the label ${LABEL}; it was not created by this script, so it is left alone. Remove or rename it yourself, or use another Docker context."
}

# The host port the fixture container publishes 5432 on, or nothing.
published_port() {
  docker inspect --type container \
    --format '{{ range (index .HostConfig.PortBindings "5432/tcp") }}{{ .HostPort }}{{ end }}' \
    "$CONTAINER"
}

# Waits until the server accepts TCP connections and answers a query.
# During its first start the image runs a temporary server without TCP, then restarts,
# so a check over 127.0.0.1 only passes once the final server is up.
wait_ready() {
  local container="$1" attempt
  for attempt in $(seq 1 120); do
    if [[ "$(docker inspect --type container --format '{{ .State.Running }}' "$container" 2>/dev/null)" != "true" ]]; then
      docker logs --tail 50 "$container" >&2 || true
      die "container ${container} is not running"
    fi
    if docker exec "$container" pg_isready -q -h 127.0.0.1 -p 5432 -U postgres >/dev/null 2>&1 &&
      docker exec "$container" psql -h 127.0.0.1 -p 5432 -U postgres -d postgres \
        -X -A -t -q -c 'select 1' >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.5
  done
  docker logs --tail 50 "$container" >&2 || true
  die "server in ${container} did not accept connections in time (attempt ${attempt})"
}

# Runs one SQL command as the superuser over the container's local socket and prints the value.
admin_sql() {
  local container="$1" sql="$2"
  docker exec "$container" psql -U postgres -d postgres -X -A -t -q -v ON_ERROR_STOP=1 -c "$sql"
}

enable_tls() {
  local container="$1" output data_dir ssl attempt
  [[ -n "$container" ]] || usage

  # Generate the certificate authority and the server certificate once, inside the container.
  # openssl reports progress on stderr, so its output is shown only when it fails.
  if ! output="$(docker exec -e TLS_DIR="$TLS_DIR" "$container" bash -euo pipefail -c '
    if [[ -s "$TLS_DIR/ca.crt" && -s "$TLS_DIR/server.crt" && -s "$TLS_DIR/server.key" ]]; then
      exit 0
    fi
    mkdir -p "$TLS_DIR"
    cd "$TLS_DIR"
    rm -f ca.crt ca.key ca.srl server.crt server.key server.csr server.ext
    openssl req -x509 -new -nodes -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
      -keyout ca.key -out ca.crt -days 3650 -subj "/CN=noetaxis test CA" \
      -addext "basicConstraints=critical,CA:TRUE" \
      -addext "keyUsage=critical,keyCertSign,cRLSign"
    openssl req -new -nodes -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
      -keyout server.key -out server.csr -subj "/CN=localhost"
    printf "%s\n" \
      "basicConstraints=critical,CA:FALSE" \
      "keyUsage=critical,digitalSignature,keyEncipherment" \
      "extendedKeyUsage=serverAuth" \
      "subjectAltName=DNS:localhost" > server.ext
    openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
      -out server.crt -days 3650 -extfile server.ext
    rm -f server.csr server.ext
    chmod 600 ca.key server.key
  ' 2>&1)"; then
    printf '%s\n' "$output" >&2
    die "could not generate the test certificates in ${container}"
  fi

  data_dir="$(admin_sql "$container" 'SHOW data_directory')"
  [[ -n "$data_dir" ]] || die "could not read data_directory from ${container}"

  docker exec -e TLS_DIR="$TLS_DIR" -e DATA_DIR="$data_dir" "$container" bash -euo pipefail -c '
    install -o postgres -g postgres -m 0644 "$TLS_DIR/server.crt" "$DATA_DIR/server.crt"
    install -o postgres -g postgres -m 0600 "$TLS_DIR/server.key" "$DATA_DIR/server.key"
  '

  admin_sql "$container" 'ALTER SYSTEM SET ssl = on' >/dev/null
  admin_sql "$container" 'SELECT pg_reload_conf()' >/dev/null

  # The reload is asynchronous; a new session sees the new value once the postmaster applied it.
  ssl=""
  for attempt in $(seq 1 40); do
    ssl="$(admin_sql "$container" 'SHOW ssl')"
    [[ "$ssl" == "on" ]] && break
    sleep 0.25
  done
  if [[ "$ssl" != "on" ]]; then
    docker logs --tail 20 "$container" >&2 || true
    die "ssl is '${ssl}' on ${container} after reload (attempt ${attempt}); see the server log above"
  fi

  mkdir -p "$CA_DIR"
  docker cp "${container}:${TLS_DIR}/ca.crt" "$CA_FILE" >/dev/null
  log "TLS is on in ${container}; CA certificate at ${CA_FILE}"
}

start() {
  local state port
  state="$(container_state)"
  case "$state" in
    foreign)
      refuse_foreign
      ;;
    running | stopped)
      port="$(published_port)"
      if [[ "$port" != "$PORT" ]]; then
        die "${CONTAINER} publishes port ${port:-none}, not ${PORT}; run 'bash scripts/postgres-fixture.sh stop' first or set NOETAXIS_PG_PORT=${port}"
      fi
      if [[ "$state" == "stopped" ]]; then
        log "starting the existing ${CONTAINER}"
        docker start "$CONTAINER" >/dev/null
      else
        log "reusing the running ${CONTAINER}"
      fi
      ;;
    missing)
      log "starting ${CONTAINER} (${IMAGE}) on 127.0.0.1:${PORT}"
      docker run -d \
        --name "$CONTAINER" \
        --label "$LABEL" \
        -p "127.0.0.1:${PORT}:5432" \
        -e POSTGRES_PASSWORD="$PASSWORD" \
        -e POSTGRES_DB="$DATABASE" \
        "$IMAGE" >/dev/null
      ;;
  esac
  wait_ready "$CONTAINER"
  enable_tls "$CONTAINER"
}

url() {
  printf 'postgres://postgres:%s@localhost:%s/%s' "$PASSWORD" "$PORT" "$DATABASE"
}

print_env() {
  printf 'export NOETAXIS_TEST_POSTGRES_URL=%s\n' "$(url)"
  printf 'export NOETAXIS_TEST_POSTGRES_CA=%s\n' "$CA_FILE"
}

run() {
  [[ $# -gt 0 ]] || usage
  start
  NOETAXIS_TEST_POSTGRES_URL="$(url)"
  NOETAXIS_TEST_POSTGRES_CA="$CA_FILE"
  export NOETAXIS_TEST_POSTGRES_URL NOETAXIS_TEST_POSTGRES_CA
  exec "$@"
}

stop() {
  case "$(container_state)" in
    foreign)
      refuse_foreign
      ;;
    missing)
      log "no ${CONTAINER} to remove"
      ;;
    *)
      docker rm -f -v "$CONTAINER" >/dev/null
      log "removed ${CONTAINER}"
      ;;
  esac
}

[[ $# -gt 0 ]] || usage
command="$1"
shift
case "$command" in
  start) start ;;
  enable-tls) enable_tls "${1:-}" ;;
  env) print_env ;;
  run) run "$@" ;;
  stop) stop ;;
  *) usage ;;
esac
