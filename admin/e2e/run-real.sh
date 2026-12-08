#!/usr/bin/env bash
# Boot a throw-away PostgreSQL 16 and ochna-server, then run the real-server browser e2e (e2e/real.mjs).
#
#   pnpm smoke:real:boot            (from admin/)
#
# Everything is configurable through the environment; the defaults pick ports and paths that do not collide
# with `crates/scripts/test-pg.sh` defaults (5433):
#   REAL_PG_PORT (5441)  REAL_PG_DIR (/tmp/ochna-pg-realE2E)  REAL_PG_SOCK (/tmp/pgsock-realE2E)
#   REAL_SERVER_PORT (8095)  REAL_ADMIN_PORT (5180)  REAL_ACCESS_TTL_SECS (6)
#   OCHNA_SERVER_BIN  path of a built ochna-server (default: cargo build into CARGO_TARGET_DIR)
#   REAL_KEEP=1  leave postgres running afterwards
# Postgres and the server are stopped on exit (also on failure) and the database is dropped.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
admin="$(cd "$here/.." && pwd)"
repo="$(cd "$admin/.." && pwd)"

export PGPORT="${REAL_PG_PORT:-5441}"
export PGDATA_DIR="${REAL_PG_DIR:-/tmp/ochna-pg-realE2E}"
export PGSOCKDIR="${REAL_PG_SOCK:-/tmp/pgsock-realE2E}"
server_port="${REAL_SERVER_PORT:-8095}"
admin_port="${REAL_ADMIN_PORT:-5180}"
ttl="${REAL_ACCESS_TTL_SECS:-6}"
db="ochna_real_$$"
admin_email="admin@example.com"
admin_password="real e2e admin password"
pgbin="${PGBIN:-/usr/lib/postgresql/16/bin}"

mkdir -p "$PGSOCKDIR"
chmod 777 "$PGSOCKDIR"
# test-pg.sh runs postgres as the `postgres` user when we are root; it needs to reach the socket directory.
"$repo/crates/scripts/test-pg.sh" start >/dev/null

as_pg() { if [ "$(id -u)" -eq 0 ]; then su postgres -s /bin/bash -c "$*"; else bash -c "$*"; fi; }
as_pg "$pgbin/createdb -h '$PGSOCKDIR' -p $PGPORT -U postgres '$db'"

server_pid=""
cleanup() {
  [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null || true
  as_pg "$pgbin/dropdb --force --if-exists -h '$PGSOCKDIR' -p $PGPORT -U postgres '$db'" 2>/dev/null || true
  as_pg "$pgbin/dropdb --force --if-exists -h '$PGSOCKDIR' -p $PGPORT -U postgres '${db}_gate3'" 2>/dev/null || true
  if [ "${REAL_KEEP:-0}" != "1" ]; then "$repo/crates/scripts/test-pg.sh" stop >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

bin="${OCHNA_SERVER_BIN:-}"
if [ -z "$bin" ]; then
  (cd "$repo" && cargo build -p ochna-server --bin ochna-server)
  bin="${CARGO_TARGET_DIR:-$repo/target}/debug/ochna-server"
fi

url="http://127.0.0.1:$server_port"
gate3_port="${REAL_GATE3_PORT:-5181}"
log="${REAL_SERVER_LOG:-/tmp/ochna-real-e2e-server.log}"

# start_server <database> [access token ttl in seconds]: boots ochna-server on a database and waits until it is healthy.
start_server() {
  [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null && wait "$server_pid" 2>/dev/null || true
  DATABASE_URL="postgres://postgres@127.0.0.1:$PGPORT/$1" \
  OCHNA_BIND="127.0.0.1:$server_port" \
  OCHNA_ADMIN_EMAIL="$admin_email" \
  OCHNA_ADMIN_PASSWORD="$admin_password" \
  OCHNA_JWT_SECRET="real-e2e-secret-real-e2e-secret-0123456789" \
  OCHNA_CORS_ORIGINS="http://127.0.0.1:$admin_port,http://127.0.0.1:$gate3_port" \
  OCHNA_ACCESS_TOKEN_TTL_SECS="${2:-$ttl}" \
  OCHNA_LOGIN_MAX_FAILURES=3 \
  OCHNA_LOGIN_BASE_DELAY_SECS=3 \
    "$bin" >"$log" 2>&1 &
  server_pid=$!
  for _ in $(seq 1 100); do
    curl -sf "$url/health" >/dev/null 2>&1 && break
    kill -0 "$server_pid" 2>/dev/null || { echo "server died:"; tail -20 "$log"; exit 1; }
    sleep 0.2
  done
  curl -sf "$url/health" >/dev/null || { echo "server did not come up:"; tail -20 "$log"; exit 1; }
}

start_server "$db"

cd "$admin"
OCHNA_URL="$url" \
OCHNA_ADMIN_EMAIL="$admin_email" \
OCHNA_ADMIN_PASSWORD="$admin_password" \
REAL_ADMIN_PORT="$admin_port" \
REAL_ACCESS_TTL_SECS="$ttl" \
REAL_LOGIN_MAX_FAILURES=3 \
  pnpm smoke:real

# Roadmap exit gate 3 (docs/roadmap.md): the agent panel, the review screen and a non-administrator approver, on a
# fresh database (e2e/gate3.mjs sets up its own collection, roles, people and agent through the REST API).
as_pg "$pgbin/createdb -h '$PGSOCKDIR' -p $PGPORT -U postgres '${db}_gate3'"
start_server "${db}_gate3" 900
cd "$admin"
OCHNA_URL="$url" \
OCHNA_ADMIN_EMAIL="$admin_email" \
OCHNA_ADMIN_PASSWORD="$admin_password" \
REAL_ADMIN_PORT="$gate3_port" \
  pnpm smoke:gate3:real
