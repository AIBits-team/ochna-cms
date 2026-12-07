#!/usr/bin/env bash
# dev-postgres.sh - run a throwaway local PostgreSQL 16 cluster WITHOUT Docker.
#
# For machines that have the PostgreSQL 16 server binaries installed
# (initdb, pg_ctl, postgres, psql, createdb) but no Docker.
#
# Usage:
#   infra/dev-postgres.sh start     # init the cluster on first run, then start it
#   infra/dev-postgres.sh stop      # stop it (data is kept)
#   infra/dev-postgres.sh restart
#   infra/dev-postgres.sh status
#   infra/dev-postgres.sh psql [args...]   # open psql against the dev database
#   infra/dev-postgres.sh url       # print the connection URL
#   infra/dev-postgres.sh destroy   # stop and DELETE the cluster and its data
#
# Environment overrides:
#   OCHNA_PG_PORT    TCP port                   (default 5432)
#   OCHNA_PG_USER    superuser name             (default ochna)
#   OCHNA_PG_DB      database created on init   (default ochna)
#   OCHNA_PG_BASE    directory holding data+log (default <repo>/.dev/postgres,
#                    or /var/tmp/ochna-dev-postgres when run as root)
#   OCHNA_PG_SOCKET_DIR  unix socket directory  (default /tmp)
#   PG_BIN           directory with the PostgreSQL 16 binaries
#                    (default: `pg_config --bindir`, then /usr/lib/postgresql/16/bin,
#                     then whatever is on PATH)
#
# Running as root: PostgreSQL refuses to run as root, so when invoked as root this
# script runs every server-side command as the `postgres` system user via `su`.
# The base directory is then created and chowned to `postgres`. The user must exist.
#
# SECURITY: the cluster uses `trust` authentication and listens on 127.0.0.1 only.
# It is for local development and tests. Do not use it for anything else.
#
# The default port matches infra/docker-compose.yml; do not run both at once, or set
# OCHNA_PG_PORT to something else.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

PORT="${OCHNA_PG_PORT:-5432}"
PGUSER_NAME="${OCHNA_PG_USER:-ochna}"
DB_NAME="${OCHNA_PG_DB:-ochna}"
SOCKET_DIR="${OCHNA_PG_SOCKET_DIR:-/tmp}"

if [[ "$(id -u)" -eq 0 ]]; then
  AS_ROOT=1
  BASE="${OCHNA_PG_BASE:-/var/tmp/ochna-dev-postgres}"
else
  AS_ROOT=0
  BASE="${OCHNA_PG_BASE:-${REPO_ROOT}/.dev/postgres}"
fi
DATA_DIR="${BASE}/data"
LOG_FILE="${BASE}/postgres.log"

die() { echo "dev-postgres: $*" >&2; exit 1; }

# --- locate binaries ---------------------------------------------------------
find_bindir() {
  local d
  if [[ -n "${PG_BIN:-}" ]]; then
    echo "${PG_BIN}"; return
  fi
  if command -v pg_config >/dev/null 2>&1; then
    d="$(pg_config --bindir 2>/dev/null || true)"
    if [[ -n "${d}" && -x "${d}/pg_ctl" ]]; then echo "${d}"; return; fi
  fi
  if [[ -x /usr/lib/postgresql/16/bin/pg_ctl ]]; then
    echo /usr/lib/postgresql/16/bin; return
  fi
  if command -v pg_ctl >/dev/null 2>&1; then
    dirname "$(command -v pg_ctl)"; return
  fi
  return 1
}

BINDIR="$(find_bindir)" || die "PostgreSQL binaries not found. Install PostgreSQL 16 or set PG_BIN."
for b in initdb pg_ctl postgres psql createdb pg_isready; do
  [[ -x "${BINDIR}/${b}" ]] || die "missing ${BINDIR}/${b} (set PG_BIN to a PostgreSQL 16 bin directory)"
done
PG_VERSION_OUT="$("${BINDIR}/postgres" --version)"
case "${PG_VERSION_OUT}" in
  *" 16."*|*" 16 "*) ;;
  *) die "expected PostgreSQL 16, found: ${PG_VERSION_OUT} (${BINDIR})" ;;
esac

# --- run a command as the right user ----------------------------------------
# Non-root: run directly. Root: run as `postgres` via su (arguments are shell-quoted).
run() {
  if [[ "${AS_ROOT}" -eq 1 ]]; then
    local cmd
    printf -v cmd '%q ' "$@"
    su postgres -s /bin/bash -c "${cmd}"
  else
    "$@"
  fi
}

prepare_base() {
  if [[ "${AS_ROOT}" -eq 1 ]]; then
    id postgres >/dev/null 2>&1 || die "running as root requires a 'postgres' system user"
    mkdir -p "${BASE}"
    chown postgres "${BASE}"
    chmod 700 "${BASE}"
  else
    mkdir -p "${BASE}"
  fi
}

is_running() {
  run "${BINDIR}/pg_ctl" -D "${DATA_DIR}" status >/dev/null 2>&1
}

init_cluster() {
  [[ -f "${DATA_DIR}/PG_VERSION" ]] && return 0
  echo "Initialising PostgreSQL 16 cluster in ${DATA_DIR} ..."
  prepare_base
  run "${BINDIR}/initdb" -D "${DATA_DIR}" -U "${PGUSER_NAME}" -E UTF8 \
    --auth-local=trust --auth-host=trust >/dev/null
  NEW_CLUSTER=1
}

cmd_start() {
  NEW_CLUSTER=0
  prepare_base
  init_cluster
  if is_running; then
    echo "PostgreSQL is already running (port ${PORT})."
  else
    run "${BINDIR}/pg_ctl" -D "${DATA_DIR}" -l "${LOG_FILE}" -w -t 60 \
      -o "-p ${PORT} -c listen_addresses=127.0.0.1 -c unix_socket_directories=${SOCKET_DIR}" \
      start >/dev/null || { echo "--- last log lines ---" >&2; tail -n 20 "${LOG_FILE}" >&2 || true; die "start failed"; }
    echo "PostgreSQL started on 127.0.0.1:${PORT}."
  fi
  # Create the dev database if it does not exist yet.
  local exists
  exists="$(run "${BINDIR}/psql" -h "${SOCKET_DIR}" -p "${PORT}" -U "${PGUSER_NAME}" -d postgres -Atc \
    "SELECT 1 FROM pg_database WHERE datname = '${DB_NAME}'")"
  if [[ "${exists}" != "1" ]]; then
    run "${BINDIR}/createdb" -h "${SOCKET_DIR}" -p "${PORT}" -U "${PGUSER_NAME}" "${DB_NAME}"
    echo "Created database '${DB_NAME}'."
  fi
  echo "URL: $(cmd_url)"
}

cmd_stop() {
  if [[ ! -f "${DATA_DIR}/PG_VERSION" ]] || ! is_running; then
    echo "PostgreSQL is not running."; return 0
  fi
  run "${BINDIR}/pg_ctl" -D "${DATA_DIR}" -m fast -w stop >/dev/null
  echo "PostgreSQL stopped."
}

cmd_status() {
  if [[ -f "${DATA_DIR}/PG_VERSION" ]] && is_running; then
    echo "running (port ${PORT}, data ${DATA_DIR})"
  else
    echo "stopped"; return 3
  fi
}

cmd_url() { echo "postgres://${PGUSER_NAME}@127.0.0.1:${PORT}/${DB_NAME}"; }

cmd_psql() {
  run "${BINDIR}/psql" -h "${SOCKET_DIR}" -p "${PORT}" -U "${PGUSER_NAME}" -d "${DB_NAME}" "$@"
}

cmd_destroy() {
  cmd_stop
  [[ -n "${BASE}" && "${BASE}" != "/" ]] || die "refusing to remove '${BASE}'"
  rm -rf -- "${BASE}"
  echo "Removed ${BASE}."
}

case "${1:-}" in
  start)   cmd_start ;;
  stop)    cmd_stop ;;
  restart) cmd_stop; cmd_start ;;
  status)  cmd_status ;;
  url)     cmd_url ;;
  psql)    shift; cmd_psql "$@" ;;
  destroy) cmd_destroy ;;
  *) sed -n '2,/^$/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac
