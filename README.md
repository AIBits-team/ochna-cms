# Ochna CMS

Ochna is an open-source headless CMS written in Rust. Content models are defined at
runtime and stored as real PostgreSQL tables, and one permission enforcement point guards
every request. Today the content is served over REST; GraphQL and SOAP (with gRPC and OData
considered later) are planned. The admin interface is a Svelte 5 + SvelteKit single-page app.

**Status: pre-alpha, Phase 1 of the [roadmap](docs/roadmap.md) in progress.** The core works
end to end and you can run it locally, but the API is not stable, nothing is hardened for
production, and no releases exist yet.

**Licence: Apache-2.0** (see `LICENSE`, set when the repository was created; revisit before the first public release if needed).

## What works today

- **Runtime content models.** Create collections and fields through the API (string, text,
  integer, bigint, boolean, decimal, timestamp, uuid, json); each collection is a PostgreSQL
  table. Schema changes are transactional, are classified as instant, rewrite or destructive,
  can be previewed with `dry_run`, and reach every node of a cluster within milliseconds.
- **Items REST API.** Create, read, update and delete items, in bulk too, with a JSON filter
  language, sorting, field selection, paging and total counts. A live OpenAPI 3.1 document at
  `/openapi.json`.
- **Authentication and permissions.** Email/password login with rotating refresh tokens,
  API tokens, login throttling, roles, and per-collection permissions with field allow-lists,
  row filters, validation and presets. A **Public** role governs anonymous access.
- **Content workflow.** Opt-in draft / published / archived status per collection, drafts hidden from read-only callers,
  a `publish` permission and scheduled publish and unpublish, the same in REST, GraphQL and SOAP
  ([docs/content-workflow.md](docs/content-workflow.md)).
- **Admin UI.** Content browser and editor, collection builder with plan review, roles and
  permission matrix, users and API tokens, plus a mock mode that needs no server.
- **Omnichannel publishing.** Publish one approved, scheduled post to Telegram, a Facebook Page and Mastodon
  (`/omni`): encrypted channel credentials, per-channel rate limits and back-off, retries that do not duplicate, results
  recorded. Tested against local servers that follow each platform's API; not yet run against the real platforms
  ([docs/omni.md](docs/omni.md), [runbook](docs/omni-runbook.md)). Off until `OCHNA_OMNI_SECRET_KEY` is set.
- **JavaScript/TypeScript SDK** with generated types (`sdks/js`, not published yet).
- **Local tooling.** docker compose for PostgreSQL, a no-Docker PostgreSQL script, `just`
  recipes, a server container image, and CI with PostgreSQL 16.

Not built yet: GraphQL/SOAP, hybrid collections (designed, [ADR-018](docs/adr/018-flex-unique-promotion-and-relations.md)), relations with integrity (foreign keys), single-attribute promotion, file storage, omni-channel publishing, plugins, serving the admin from the server binary, and release packaging. See the
[roadmap](docs/roadmap.md) for the plan and the current state.

## Quickstart

The full walkthrough, from a fresh checkout to an API with public read access, the admin and
the SDK, is in **[docs/quickstart.md](docs/quickstart.md)**. The short version, with Docker:

```sh
just dev-up                    # PostgreSQL 16 in docker (or: just dev-pg-start, no Docker)
just run                       # the server on http://localhost:8080, development mode
curl localhost:8080/health     # {"status":"ok"}
just admin-mock                # the admin UI with an in-memory backend, no server needed
```

`just run` uses `OCHNA_DEV_INSECURE=1` (random signing key, any CORS origin) and creates the
administrator `admin@example.com` / `change-me-please-123`. Do not use development mode in
production; every setting is documented in [docs/configuration.md](docs/configuration.md).

Prerequisites: a Rust toolchain via [rustup](https://rustup.rs) (the repository's
`rust-toolchain.toml` selects stable with rustfmt and clippy), PostgreSQL 16 (Docker with
Compose, or local binaries), [just](https://github.com/casey/just) (optional),
[cargo-nextest](https://nexte.st) to run tests, and Node.js 22 with [pnpm](https://pnpm.io) 10
for the admin and the SDK.

### Common recipes

| Recipe | What it does |
| ------ | ------------ |
| `just dev-up` / `just dev-down` | Start / stop PostgreSQL with docker compose (`just dev-up-bus` adds NATS and Valkey, unused by the server for now; `just dev-up-app` also runs the server image) |
| `just dev-pg-start` / `just dev-pg-stop` | Start / stop a local non-docker PostgreSQL cluster |
| `just run` | Run the server in development mode against the dev database |
| `just test` | Run Rust tests with cargo-nextest, plus doctests (needs PostgreSQL) |
| `just fmt` / `just lint` | Format; rustfmt check, clippy (`-D warnings`), admin check and lint |
| `just deny` | cargo-deny: advisories, bans, sources, licences |
| `just admin-dev` / `just admin-mock` / `just admin-build` | Admin dev server against the real API / against the mock / static build to `admin/build` |
| `just sdk-build` | Build the JS SDK into `sdks/js/dist` |
| `just docker-build` | Build the server container image |
| `just db-reset` | Drop and recreate the development database (destructive) |

## Repository layout

| Path | Contents |
| ---- | -------- |
| `crates/` | Rust workspace: `ochna-server` (binary, REST, enforcement) and the libraries `ochna-core`, `ochna-db`, `ochna-schema`, `ochna-query`, `ochna-auth`; `crates/scripts/test-pg.sh` starts a PostgreSQL for the tests |
| `admin/` | Svelte 5 + SvelteKit admin SPA (pnpm), built as a static site |
| `sdks/js/` | `@ochna/client`: TypeScript client and `ochna codegen` type generator |
| `docs/` | Quickstart, configuration, architecture overview, roadmap, API contracts and ADRs |
| `infra/` | docker-compose, server Dockerfile, local PostgreSQL helper script |
| `conformance/` | Cross-protocol conformance suite: every scenario through REST, GraphQL and SOAP, with a generated report ([conformance/README.md](conformance/README.md)) |

The stack: Rust, PostgreSQL 16, Svelte 5 / SvelteKit (admin, pnpm). NATS JetStream and Valkey
are part of the design (ADR-004) and the compose file, but the server does not use them yet.

## Documentation

- [Quickstart](docs/quickstart.md)
- [Configuration reference](docs/configuration.md)
- [Architecture overview](docs/architecture-overview.md)
- HTTP API: [schema endpoints](docs/api-phase0.md), [auth, items, administration, OpenAPI](docs/api-phase1.md)
- [Resilience and the chaos suite](docs/resilience.md)
- [Roadmap](docs/roadmap.md)
- [Architecture decision records](docs/adr/README.md)
- [Admin UI](admin/README.md) and [JavaScript SDK](sdks/js/README.md)

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).
