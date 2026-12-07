# syntax=docker/dockerfile:1.7
#
# Ochna CMS server image.
#
# Build from the REPOSITORY ROOT (the build context must contain crates/ and admin/):
#   docker build -f infra/Dockerfile -t ochna-server:dev .
#
# Stages:
#   1. admin-build : builds the SvelteKit static SPA (pnpm) -> admin/build
#   2. chef/planner/builder : cargo-chef dependency caching, then release build
#   3. runtime     : debian slim, non-root user, binary + admin static files
#
# TODO: confirm the items below once crates/ and admin/ settle:
#   - OCHNA_BIN: name of the server binary target (currently "ochna-server", per crates/ochna-server/Cargo.toml).
#   - How the admin SPA is embedded (ADR-005 says "embedded in the binary"). The
#     builder stage copies admin/build in BEFORE compiling so a compile-time embed
#     works; the runtime stage also ships the files in ADMIN_DIR as a fallback.
#   - The server's listen port, health endpoint and the env var that overrides the
#     admin directory (none is assumed here).
#   - Runtime libraries: add libssl3 below if any dependency uses native-tls/OpenSSL.

ARG RUST_VERSION=1
ARG NODE_VERSION=22
ARG DEBIAN_RELEASE=bookworm
ARG OCHNA_BIN=ochna-server

# ---------------------------------------------------------------------------
# 1. Admin SPA
# ---------------------------------------------------------------------------
FROM node:${NODE_VERSION}-${DEBIAN_RELEASE}-slim AS admin-build
ENV PNPM_HOME=/pnpm
ENV PATH=$PNPM_HOME:$PATH
# Corepack picks the pnpm version from "packageManager" in admin/package.json.
# TODO: admin/package.json has no "packageManager" field yet; add one (e.g. pnpm@10.x) so
# the version is pinned. Until then corepack uses its bundled default.
RUN corepack enable
WORKDIR /app/admin
# Copy manifests first so dependency installation is cached.
COPY admin/package.json admin/pnpm-lock.yaml ./
RUN --mount=type=cache,id=pnpm,target=/pnpm/store \
    pnpm install --frozen-lockfile
COPY admin/ ./
# TODO: confirm the admin build script emits to admin/build (adapter-static).
RUN pnpm run build

# ---------------------------------------------------------------------------
# 2. Rust build with cargo-chef
# ---------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS chef
RUN cargo install cargo-chef --locked
WORKDIR /app

FROM chef AS planner
COPY Cargo.toml Cargo.lock* rust-toolchain.toml ./
COPY crates/ crates/
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
ARG OCHNA_BIN
# Native build dependencies. TODO: add what the dependency tree needs
# (e.g. pkg-config, libssl-dev, protobuf-compiler, cmake) once known.
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config build-essential \
    && rm -rf /var/lib/apt/lists/*
COPY --from=planner /app/recipe.json recipe.json
# Cache all dependencies; this layer only rebuilds when the dependency graph changes.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    cargo chef cook --release --locked --recipe-path recipe.json
COPY Cargo.toml Cargo.lock* rust-toolchain.toml ./
COPY crates/ crates/
# Built admin assets (needed at compile time if they are embedded in the binary).
COPY --from=admin-build /app/admin/build admin/build
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    cargo build --release --locked --bin "${OCHNA_BIN}" \
    && cp "target/release/${OCHNA_BIN}" /ochna-server

# ---------------------------------------------------------------------------
# 3. Runtime
# ---------------------------------------------------------------------------
FROM debian:${DEBIAN_RELEASE}-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 ochna \
    && useradd --system --uid 10001 --gid ochna --home-dir /nonexistent \
        --no-create-home --shell /usr/sbin/nologin ochna

COPY --from=builder /ochna-server /usr/local/bin/ochna-server
# Static admin files (fallback / inspection copy; see TODO at top of file).
ARG ADMIN_DIR=/usr/share/ochna/admin
COPY --from=admin-build /app/admin/build ${ADMIN_DIR}

USER ochna:ochna
# TODO: EXPOSE <port> and HEALTHCHECK once the server's port and health endpoint exist.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ochna-server"]
