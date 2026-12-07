# Contributing to Ochna CMS

Ochna is pre-alpha and the design is still moving. Before starting non-trivial work,
open an issue or discussion so we can check it fits the [roadmap](docs/roadmap.md) and
the [ADRs](docs/adr/README.md).

> TODO: add a code of conduct and security-reporting policy before accepting external
> contributions. TODO: decide whether contributions need a sign-off (for example DCO) or
> a contributor agreement; this is tied to the undecided project licence.

## Development setup

Install:

- Rust via [rustup](https://rustup.rs). `rust-toolchain.toml` selects stable with
  `rustfmt` and `clippy` automatically.
- [just](https://github.com/casey/just), [cargo-nextest](https://nexte.st) and
  [cargo-deny](https://github.com/EmbarkStudios/cargo-deny):
  `cargo install just cargo-nextest cargo-deny --locked` (or use your package manager).
- Docker with Compose (or PostgreSQL 16 binaries for `infra/dev-postgres.sh`).
- Node.js 22 and [pnpm](https://pnpm.io) 10 for the admin in `admin/` and the SDK in `sdks/js/`
  (the admin pins its pnpm version in `packageManager`; `corepack enable` picks it up).

Then:

```sh
just dev-up       # PostgreSQL 16 (or `just dev-pg-start` without Docker)
just test         # needs the database above; see docs/configuration.md for TEST_DATABASE_URL
just run          # the server on http://localhost:8080 (development mode)
just admin-dev    # the admin against it, or `just admin-mock` for no server at all
```

[docs/quickstart.md](docs/quickstart.md) walks through a full first run.

Run `just lint` and `just test` before pushing. CI (`.github/workflows/ci.yml`) runs:
`cargo fmt --check`, `cargo clippy -D warnings`, `cargo nextest` against a PostgreSQL 16
service, `cargo deny check advisories bans sources licenses`, a container image build, and for the
admin `pnpm install`, `check`, `lint`, `test`, `build`.

Notes:

- Do not run `docker compose` PostgreSQL and `infra/dev-postgres.sh` on the same port at
  once (set `OCHNA_PG_PORT` for one of them).
- The tests use `TEST_DATABASE_URL` (the `just` recipes default it to the dev database as a
  superuser). `crates/scripts/test-pg.sh start` starts a disposable PostgreSQL for them, for
  example `PGPORT=5443 PGDATA_DIR=/tmp/ochna-pg-a PGSOCKDIR=/tmp/pgsock-a crates/scripts/test-pg.sh start`,
  which also prints the URL to export.
- `cargo deny` fails on a new licence or advisory: add the licence to `deny.toml` only after
  checking it is compatible with Apache-2.0, and an ignored advisory needs a written reason.
- `just db-reset` deletes the development database.
- Source files follow `.editorconfig`.

## Commit convention

We use [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>(<optional scope>): <summary in imperative mood>

<optional body: what and why>
```

Types: `feat`, `fix`, `docs`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`.
Mark breaking changes with `!` after the type/scope or a `BREAKING CHANGE:` footer. Keep
commits focused; reference issues in the footer (`Refs #123`). TODO: confirm scopes
(likely crate and area names) once the workspace layout is final.

## ADR and RFC process

- **ADR** (architecture decision record): for a decision that is hard to reverse or that
  affects several components, such as storage, protocols, deployment model or security
  model. Copy [docs/adr/template.md](docs/adr/template.md) to the next number, fill in
  Status, Context, Decision, Consequences and Alternatives considered, and open a pull
  request. New ADRs start as `Proposed`; the status changes to `Accepted` when the PR is
  approved and merged. Never rewrite an accepted ADR: add a new one that supersedes it
  and update the old one's status line.
- **RFC**: for larger or user-facing proposals (new public API surface, plugin
  interfaces, protocol behaviour) that need discussion before design is settled. TODO:
  define the RFC location (proposed: `docs/rfcs/`), template and approval rules. Until
  then, open an issue titled `RFC: ...`; an accepted RFC usually results in one or more
  ADRs.

## Testing expectations

- New behaviour comes with tests; bug fixes come with a regression test.
- Unit tests live next to the code; integration tests use a real PostgreSQL 16 (not
  mocks) via `just dev-up` or `just dev-pg-start`. Tests must not depend on the data
  left by other tests.
- Permission-related changes need tests in the permission matrix (roadmap Phase 1 gate).
- Anything that adds or changes protocol behaviour (REST, GraphQL, SOAP) should be
  covered by a scenario of the cross-protocol conformance suite in `conformance/`
  (`just conformance`, roadmap Phase 2 gate).
- Schema-changing code needs tests for the transactional DDL and for snapshot
  invalidation across two nodes.
- The admin needs `check`, `lint` and `test` passing, and `build` succeeding.
- Clippy warnings are errors; do not silence a lint without a comment saying why.
- Dependencies: `cargo deny` must pass. The dependency licence policy is a TODO (see
  `deny.toml`).

## Pull requests

- Keep PRs small and focused; describe what changed and why, and link the issue or ADR.
- CI must be green. Update docs (and the ADR index) when behaviour or decisions change.
