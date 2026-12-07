# Ochna CMS task runner. Install `just`: https://github.com/casey/just
# Run `just` with no arguments to list recipes.

set shell := ["bash", "-euo", "pipefail", "-c"]

compose := "docker compose -f infra/docker-compose.yml"

# Development defaults only; match infra/docker-compose.yml and infra/dev-postgres.sh.
export DATABASE_URL := env_var_or_default("DATABASE_URL", "postgres://ochna:ochna@127.0.0.1:5432/ochna")
# The integration tests create throw-away schemas/databases here, so the user must be a superuser
# (true for both the compose and the dev-postgres.sh defaults). CI uses the same value.
export TEST_DATABASE_URL := env_var_or_default("TEST_DATABASE_URL", "postgres://ochna:ochna@127.0.0.1:5432/ochna")
db_name := env_var_or_default("OCHNA_PG_DB", "ochna")

[private]
default:
    @just --list

# Start PostgreSQL 16 (docker) and wait until healthy. The server needs nothing else today.
dev-up:
    {{compose}} up -d --wait

# Also start NATS and Valkey (profile `bus`; the server does not use them yet).
dev-up-bus:
    {{compose}} --profile bus up -d --wait

# Build the server image and run it with postgres (profile `app`) on http://127.0.0.1:8080.
dev-up-app:
    {{compose}} --profile app up -d --build --wait

# Stop the dev services (volumes are kept; use `docker compose ... down -v` to wipe).
dev-down:
    {{compose}} --profile app --profile bus down

# Start a local PostgreSQL 16 cluster WITHOUT docker (see infra/dev-postgres.sh).
dev-pg-start:
    infra/dev-postgres.sh start

# Stop the local non-docker PostgreSQL cluster.
dev-pg-stop:
    infra/dev-postgres.sh stop

# Development mode: random JWT signing key (sessions end on restart), permissive CORS, and the first
# administrator admin@example.com / change-me-please-123. Override any variable from the environment.
# Run the server on the host against the dev database (needs `just dev-up` or `just dev-pg-start`).
run *args:
    OCHNA_DEV_INSECURE="${OCHNA_DEV_INSECURE:-1}" \
    OCHNA_ADMIN_EMAIL="${OCHNA_ADMIN_EMAIL:-admin@example.com}" \
    OCHNA_ADMIN_PASSWORD="${OCHNA_ADMIN_PASSWORD:-change-me-please-123}" \
    cargo run -p ochna-server {{args}}

# Run the Rust test suite (needs PostgreSQL: `just dev-up` or `just dev-pg-start`).
test *args:
    cargo nextest run --workspace --all-features {{args}}
    cargo test --workspace --all-features --doc

# The Phase 2 exit gate: every conformance scenario through REST, GraphQL and SOAP 1.1/1.2 (needs PostgreSQL).
# Regenerates conformance/REPORT.md; CONFORMANCE_FILTER=<id substring> runs a subset, CONFORMANCE_TRACE=<id> prints
# what each protocol answered. See conformance/README.md.
conformance *args:
    cargo test -p ochna-conformance --all-features {{args}}

# Dependency checks (advisories, bans, sources, licences); needs cargo-deny.
deny:
    cargo deny check

# Build the server container image (needs docker): ochna-server:dev
docker-build:
    docker build -f infra/Dockerfile -t ochna-server:dev .

# TODO: add admin formatting once the admin defines a format script.
# Format Rust code.
fmt:
    cargo fmt --all

# Lint everything: rustfmt check, clippy (warnings are errors) and the admin linters.
lint:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    pnpm --dir admin run check
    pnpm --dir admin run lint

# The server must allow the origin http://localhost:5173 (OCHNA_CORS_ORIGINS, or `just run`: dev mode).
# Run the admin dev server (SvelteKit) against the server on http://localhost:8080.
admin-dev:
    pnpm --dir admin install
    pnpm --dir admin run dev

# Demo accounts: admin@example.com / ochna-admin and editor@example.com / ochna-editor.
# Run the admin against its in-memory mock backend; no server or database needed.
admin-mock:
    pnpm --dir admin install
    pnpm --dir admin run dev:mock

# Build the TypeScript SDK into sdks/js/dist.
sdk-build:
    pnpm --dir sdks/js install --frozen-lockfile
    pnpm --dir sdks/js run build

# Build the static admin SPA into admin/build.
admin-build:
    pnpm --dir admin install --frozen-lockfile
    pnpm --dir admin run build

# Uses host `psql` if present, otherwise `docker compose exec` into the postgres service.
# The server applies its migrations when it starts, so run `just run` afterwards.
# Drop and recreate the dev database. DESTRUCTIVE: deletes all data in it.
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
    echo "Database {{db_name}} recreated (empty); the server creates its tables on next start."
