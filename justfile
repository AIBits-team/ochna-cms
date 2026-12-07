# Ochna CMS task runner. Install `just`: https://github.com/casey/just
# Run `just` with no arguments to list recipes.

set shell := ["bash", "-euo", "pipefail", "-c"]

compose := "docker compose -f infra/docker-compose.yml"

# Development defaults only; match infra/docker-compose.yml and infra/dev-postgres.sh.
export DATABASE_URL := env_var_or_default("DATABASE_URL", "postgres://ochna:ochna@127.0.0.1:5432/ochna")
db_name := env_var_or_default("OCHNA_PG_DB", "ochna")

[private]
default:
    @just --list

# Start postgres, nats and valkey (docker) and wait until healthy.
dev-up:
    {{compose}} up -d --wait

# Stop the dev services (volumes are kept; use `docker compose ... down -v` to wipe).
dev-down:
    {{compose}} down

# Start a local PostgreSQL 16 cluster WITHOUT docker (see infra/dev-postgres.sh).
dev-pg-start:
    infra/dev-postgres.sh start

# Stop the local non-docker PostgreSQL cluster.
dev-pg-stop:
    infra/dev-postgres.sh stop

# Run the Rust test suite (needs PostgreSQL: `just dev-up` or `just dev-pg-start`).
test *args:
    cargo nextest run --workspace {{args}}

# Format Rust code. TODO: add admin formatting once the admin defines a format script.
fmt:
    cargo fmt --all

# Lint everything: rustfmt check, clippy (warnings are errors) and the admin linters.
lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    pnpm --dir admin run check
    pnpm --dir admin run lint

# Run the admin dev server (SvelteKit).
admin-dev:
    pnpm --dir admin install
    pnpm --dir admin run dev

# Build the static admin SPA into admin/build.
admin-build:
    pnpm --dir admin install --frozen-lockfile
    pnpm --dir admin run build

# Drop and recreate the dev database. DESTRUCTIVE: deletes all data in it.
# Uses host `psql` if present, otherwise `docker compose exec` into the postgres service.
# TODO: run the server's migrations afterwards once the migration command exists.
db-reset:
    #!/usr/bin/env bash
    set -euo pipefail
    sql_drop="DROP DATABASE IF EXISTS {{db_name}} WITH (FORCE)"
    sql_create="CREATE DATABASE {{db_name}}"
    if command -v psql >/dev/null 2>&1; then
        admin_url="${DATABASE_URL%/*}/postgres"
        psql "$admin_url" -v ON_ERROR_STOP=1 -c "$sql_drop" -c "$sql_create"
    else
        {{compose}} exec -T postgres psql -U "${OCHNA_PG_USER:-ochna}" -d postgres \
            -v ON_ERROR_STOP=1 -c "$sql_drop" -c "$sql_create"
    fi
    echo "Database {{db_name}} recreated (empty). TODO: apply migrations."
