#!/usr/bin/env bash
# Throw-away PostgreSQL 16 cluster for Ochna integration tests.
#
#   crates/scripts/test-pg.sh start    # init (first time) + start, create db `ochna_test`
#   crates/scripts/test-pg.sh stop     # stop the server
#   crates/scripts/test-pg.sh destroy  # stop and delete the data directory
#   crates/scripts/test-pg.sh url      # print the TEST_DATABASE_URL to use
#   crates/scripts/test-pg.sh status
#
# postgres refuses to run as root, so when invoked as root every postgres
# command is executed through `su postgres`. Override with env vars:
#   PGBIN (default /usr/lib/postgresql/16/bin), PGDATA_DIR (default /tmp/ochna-pg),
#   PGPORT (default 5433), PGSOCKDIR (default /tmp), PGDB (default ochna_test)
set -euo pipefail

PGBIN="${PGBIN:-/usr/lib/postgresql/16/bin}"
PGDATA_DIR="${PGDATA_DIR:-/tmp/ochna-pg}"
PGPORT="${PGPORT:-5433}"
PGSOCKDIR="${PGSOCKDIR:-/tmp}"
PGDB="${PGDB:-ochna_test}"

# Run a command as the postgres OS user when we are root, else as ourselves.
as_pg() {
  if [ "$(id -u)" -eq 0 ]; then
    su postgres -s /bin/bash -c "$*"
  else
    bash -c "$*"
  fi
}

cmd="${1:-start}"
case "$cmd" in
  start)
    if [ ! -f "$PGDATA_DIR/PG_VERSION" ]; then
      mkdir -p "$PGDATA_DIR"
      [ "$(id -u)" -eq 0 ] && chown postgres:postgres "$PGDATA_DIR"
      as_pg "$PGBIN/initdb -D '$PGDATA_DIR' -U postgres --auth=trust >/dev/null"
    fi
    if ! as_pg "$PGBIN/pg_ctl -D '$PGDATA_DIR' status >/dev/null 2>&1"; then
      # fsync off: test data is disposable and this makes DDL-heavy tests faster.
      as_pg "$PGBIN/pg_ctl -D '$PGDATA_DIR' -l '$PGDATA_DIR/server.log' -w \
        -o '-p $PGPORT -k $PGSOCKDIR -c listen_addresses=127.0.0.1 -c fsync=off' start >/dev/null"
    fi
    if ! as_pg "$PGBIN/psql -h '$PGSOCKDIR' -p $PGPORT -U postgres -Atc \"select 1 from pg_database where datname='$PGDB'\"" | grep -q 1; then
      as_pg "$PGBIN/createdb -h '$PGSOCKDIR' -p $PGPORT -U postgres '$PGDB'"
    fi
    echo "postgres up on port $PGPORT, database $PGDB"
    echo "export TEST_DATABASE_URL=postgres://postgres@127.0.0.1:$PGPORT/$PGDB"
    ;;
  stop)
    as_pg "$PGBIN/pg_ctl -D '$PGDATA_DIR' -m fast stop" || true
    ;;
  destroy)
    as_pg "$PGBIN/pg_ctl -D '$PGDATA_DIR' -m fast stop" || true
    rm -rf "$PGDATA_DIR"
    ;;
  url)
    echo "postgres://postgres@127.0.0.1:$PGPORT/$PGDB"
    ;;
  status)
    as_pg "$PGBIN/pg_ctl -D '$PGDATA_DIR' status"
    ;;
  *)
    echo "usage: $0 {start|stop|destroy|url|status}" >&2
    exit 2
    ;;
esac
