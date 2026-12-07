# Ochna admin

Admin UI scaffold for Ochna CMS: Svelte 5 (runes) + SvelteKit, built as a static
SPA with `adapter-static` (SSR disabled, `index.html` fallback). TypeScript, Vite,
Vitest, plain CSS with a small token file (light/dark via `prefers-color-scheme`).
No UI framework. The package is private and carries no licence yet.

## What is in it

- **Data model** (`/`): lists collections and fields from `GET /schema`. The header
  shows the live schema version and node id, polled every 3 s. A toast-style banner
  appears when the version changes between polls.
- **New collection** (`/collections/new`): build field rows (name, type, nullable,
  unique), run a `dry_run` to get the migration plan, review each step's SQL with a
  coloured class badge (instant / rewrite / destructive), then apply. Plans with
  rewrite or destructive steps need an explicit confirm button, which sends
  `confirm: true`. If the server answers 409 with a plan at apply time, the new
  plan is shown and confirmation is requested again.
- **Connection indicator**: polls `GET /health` every 3 s.
- **Typed API client** (`src/lib/api`): fetch based; `NetworkError`, `ApiError`,
  `ProtocolError`, and `ConfirmationRequiredError` (HTTP 409 carrying a plan).
- **Mock mode**: an in-memory fake backend behind the same client.

## Requirements

Node 22+ and pnpm 10+ (`/opt/node22/bin` on this machine).

## Commands

```sh
pnpm install
pnpm dev           # dev server against a real backend
pnpm dev:mock      # dev server against the in-memory mock backend
pnpm check         # svelte-check (types)
pnpm lint          # eslint (typescript-eslint + eslint-plugin-svelte)
pnpm test          # vitest
pnpm build         # static site into build/
pnpm preview       # serve build/ locally
```

Run against a real backend with `VITE_OCHNA_URL=http://localhost:8080 pnpm dev`.
In production the static files in `build/` can be served by any web server; unknown
paths must fall back to `index.html`. Remember that `VITE_*` variables are baked in
at build time.

## Configuration

| Variable           | Default                 | Meaning                                        |
| ------------------ | ----------------------- | ---------------------------------------------- |
| `VITE_OCHNA_URL`   | `http://localhost:8080` | Backend base URL                               |
| `VITE_OCHNA_MOCK`  | unset                   | `1` uses the in-memory mock; no server needed  |

See `.env.example`. A build without `VITE_OCHNA_MOCK=1` does not include the mock code.

The backend must allow cross-origin requests from wherever the admin is served
(CORS), unless a reverse proxy puts both on one origin.

## Mock mode

`pnpm dev:mock` (or `VITE_OCHNA_MOCK=1 pnpm build`) replaces `fetch` with
`src/lib/mock/backend.ts`, which implements the phase 0 contract: `/health`,
`/schema`, `POST /schema/collections` (with `?dry_run=true` and `confirm`),
`POST /schema/collections/{name}/fields`, and `DELETE /schema/collections/{name}`.
State resets on page reload.

Dev helpers:

- A "Simulate remote change" button (mock bar under the header) bumps the schema
  version, so you can see the change banner.
- Collection names starting with `demo_rewrite_` or `demo_destructive_` get an extra
  rewrite or destructive plan step, to try the confirmation flow.
- Adding a NOT NULL field without a default (client API only) is classed `rewrite`.

## Layout

```
src/lib/api/         typed client, wire types, errors
src/lib/mock/        in-memory fake backend (fetch-compatible)
src/lib/plan.ts      plan-class display and confirmation logic
src/lib/collection-form.ts  form validation and request building
src/lib/stores/      polling state (runes)
src/lib/components/  ClassBadge, PlanView, ConnectionStatus, VersionBanner
src/lib/styles/      design tokens and base CSS
src/routes/          pages
```

Note: SvelteKit 3 removed the `$lib` alias, so internal imports use the `#lib/*`
subpath import declared in `package.json` (with explicit file extensions).
Config lives in `vite.config.ts`; there is no `svelte.config.js`.

## API assumptions

The final contract (`docs/api-phase0.md`) was not available when this was written.
The client follows the contract in the task brief, plus these guesses to verify:

- `POST /schema/collections/{name}/fields` takes one flat field object
  (`{name, type, nullable?, unique?, default?, confirm?}`).
- A confirmation-required 409 carries the plan as `plan` (or `error.plan`).
- Errors expose a message as `error` (string), `error.message`, or `message`.
- `DELETE` sends `{confirm: boolean}` in the request body.
