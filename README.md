# Ochna CMS

Ochna is an open-source headless CMS written in Rust. Content models are defined at
runtime and stored as real PostgreSQL tables; the same content is served through several
protocols (REST, GraphQL, SOAP, with gRPC and OData considered later) that share one
permission enforcement point. The admin interface is a Svelte 5 + SvelteKit single-page
app embedded in the server binary.

**Status: pre-alpha.** The design is being written down (see [docs/](docs/)) and the
code is being built. Nothing is usable or stable yet, and no releases exist.

**Licence: Apache-2.0** (see `LICENSE`, set when the repository was created; revisit before the first public release if needed).

## Stack

Rust, PostgreSQL 16, NATS JetStream, Valkey, Svelte 5 / SvelteKit (admin, pnpm).

## Quickstart (development)

Prerequisites: a Rust toolchain via [rustup](https://rustup.rs) (the repository's
`rust-toolchain.toml` selects stable with rustfmt and clippy), [just](https://github.com/casey/just),
Docker with Compose, and Node.js with [pnpm](https://pnpm.io) for the admin.
[cargo-nextest](https://nexte.st) is needed to run tests.

```sh
just dev-up        # start PostgreSQL 16, NATS (JetStream) and Valkey with docker compose
just test          # run the Rust tests
just admin-dev     # run the admin dev server
just dev-down      # stop the services
```

Without just, the equivalent is:

```sh
docker compose -f infra/docker-compose.yml up -d --wait
docker compose -f infra/docker-compose.yml down
```

No Docker? If PostgreSQL 16 binaries are installed, `infra/dev-postgres.sh start` runs a
local cluster (see the script header for usage, including running as root). NATS and
Valkey would still need to be provided separately.

The default development credentials and ports are in
[infra/docker-compose.yml](infra/docker-compose.yml); they are for local use only.

TODO: document how to run the server (`cargo run ...`) once the crates exist, and the
configuration it reads.

### Common recipes

| Recipe | What it does |
| ------ | ------------ |
| `just dev-up` / `just dev-down` | Start / stop the docker compose services |
| `just dev-pg-start` / `just dev-pg-stop` | Start / stop a local non-docker PostgreSQL cluster |
| `just test` | Run Rust tests with cargo-nextest |
| `just fmt` | Format Rust code |
| `just lint` | rustfmt check, clippy (`-D warnings`), admin check and lint |
| `just admin-dev` / `just admin-build` | Admin dev server / static build to `admin/build` |
| `just db-reset` | Drop and recreate the development database (destructive) |

## Repository layout

| Path | Contents |
| ---- | -------- |
| `crates/` | Rust workspace: the server and its libraries |
| `admin/` | Svelte 5 + SvelteKit admin SPA (pnpm) |
| `sdks/` | Client SDKs (planned; not present yet) |
| `docs/` | Architecture overview, roadmap and ADRs |
| `infra/` | docker-compose, Dockerfile, local PostgreSQL helper script |
| `conformance/` | Cross-protocol conformance suite (planned for roadmap Phase 2; not present yet) |

## Documentation

- [Architecture overview](docs/architecture-overview.md)
- [Roadmap](docs/roadmap.md)
- [Architecture decision records](docs/adr/README.md)

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).
