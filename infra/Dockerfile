# syntax=docker/dockerfile:1.7
#
# Ochna CMS server image (the `ochna-server` binary only).
#
# Build from the REPOSITORY ROOT (the build context must contain Cargo.toml, Cargo.lock
# and crates/):
#   docker build -f infra/Dockerfile -t ochna-server:dev .
#
# Run (see docs/quickstart.md and docs/configuration.md):
#   docker run --rm -p 8080:8080 \
#     -e DATABASE_URL=postgres://ochna:ochna@host.docker.internal:5432/ochna \
#     -e OCHNA_JWT_SECRET="$(head -c 48 /dev/urandom | base64 | tr -d '\n')" \
#     ochna-server:dev
#
# The admin SPA is NOT part of this image: the server does not embed or serve it (it is
# a static site in admin/, built with `pnpm build` and served by any web server; see
# docs/quickstart.md). That keeps this build Rust-only.
#
# Stages:
#   1. builder : release build of `ochna-server` with BuildKit cache mounts for the cargo
#                registry and the target directory (dependencies are not rebuilt when
#                only the workspace sources change, on the same builder).
#   2. runtime : debian slim, non-root user, tini as PID 1, HEALTHCHECK on /health.
#
# The database is reached with plain TCP: the workspace builds sqlx WITHOUT TLS support, so
# `sslmode=require` is refused. No OpenSSL or other native libraries are needed at runtime.

# 1.94 is the workspace `rust-version` (and the highest MSRV among the dependencies).
# rust-toolchain.toml is deliberately not copied: it says "stable" and would make rustup
# download another toolchain inside the build.
ARG RUST_VERSION=1.94
ARG DEBIAN_RELEASE=bookworm

# ---------------------------------------------------------------------------
# 1. Build
# ---------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
# Workspace members must exist for cargo to load the workspace, even though only ochna-server is built.
COPY conformance/ conformance/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked -p ochna-server \
    && cp target/release/ochna-server /ochna-server

# ---------------------------------------------------------------------------
# 2. Runtime
# ---------------------------------------------------------------------------
FROM debian:${DEBIAN_RELEASE}-slim AS runtime
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 ochna \
    && useradd --system --uid 10001 --gid ochna --home-dir /nonexistent \
        --no-create-home --shell /usr/sbin/nologin ochna

COPY --from=builder /ochna-server /usr/local/bin/ochna-server

# Inside a container the server must listen on all interfaces (its default is 127.0.0.1:8080).
ENV OCHNA_BIND=0.0.0.0:8080
EXPOSE 8080

# Numeric ids so orchestrators can verify "runs as non-root" (matches the useradd above).
USER 10001:10001
# /health is open (no authentication) and does not touch the database; /ready also checks it.
HEALTHCHECK --interval=10s --timeout=3s --start-period=15s --retries=5 \
    CMD ["sh", "-c", "curl -fsS http://127.0.0.1:${OCHNA_BIND##*:}/health"]
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ochna-server"]
