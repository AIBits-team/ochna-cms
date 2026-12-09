# Ochna admin

Admin UI for Ochna CMS: Svelte 5 (runes) + SvelteKit 3, built as a static SPA with
`adapter-static` (SSR disabled, `index.html` fallback). TypeScript, Vite, Vitest,
plain CSS with a small token file (light/dark via `prefers-color-scheme`). No UI
framework. The package is private and carries no licence yet.

The API contract it is built against is `docs/api-phase1.md` (and `docs/api-phase0.md`
for the schema endpoints).

## What is in it

| Route                         | What it does                                                                                                   |
| ----------------------------- | -------------------------------------------------------------------------------------------------------------- |
| `/login`                      | Email and password sign in. Shows the `Retry-After` countdown after a 429 `too_many_attempts`.                 |
| `/content`                    | Content studio home. The sidebar lists every collection from `GET /schema`.                                    |
| `/content/{collection}`       | Items table: server-side pagination, sort, column selection (`fields=`), `total_count`, search, filter builder, bulk delete. |
| `/content/{collection}/new`   | Create form generated from the field definitions (all Phase 1 types). 4xx/422 errors are mapped onto fields.   |
| `/content/{collection}/{id}`  | Edit form (only changed fields are sent) and delete with confirmation.                                         |
| `/roles`, `/roles/{id}`       | Roles list/create, and the permission matrix per collection and action (read, create, update, delete, and publish for workflow collections) with field restrictions, filter (same builder), presets and validation. Includes the `public` role. Saved with `PUT /roles/{id}/permissions`. |
| `/users`                      | Users: list, create, suspend/activate, change role.                                                            |
| `/tokens`                     | API tokens: create (the secret is shown once, with a copy button) and revoke.                                  |
| `/`                           | Data model (the Phase 0 schema view). Admin only for changes.                                                  |
| `/collections/new`            | Collection builder with dry-run plan review and destructive-change confirmation. Admin only.                   |

Roles, users, tokens and the collection builder need the `admin` role; other users see
an explanatory notice. Everything except `/login` requires a session.

### Filter builder

`FilterBuilder.svelte` produces the Ochna filter JSON and always shows it. It has a
Builder tab (conditions plus `_and` / `_or` groups with a NOT switch, nested up to 5
levels) and a JSON tab for anything the builder cannot show. Operators offered depend on the
field type (same rules as the server's `check_operator`): `_eq _neq _lt _lte _gt _gte
_in _nin _null _nnull _empty _contains _icontains _starts_with _istarts_with
_ends_with _between`. "Not empty" is sent as `{"_empty": false}`. Values may be the
variables `$CURRENT_USER`, `$CURRENT_ROLE` and `$NOW`. The server limits (depth 16,
500 conditions, 1000 `_in` values) are checked before a filter is applied. The same
component edits the filter of a permission.

## Requirements

Node 22+ and pnpm 10+ (`/opt/node22/bin` on this machine).

## Commands

```sh
pnpm install
pnpm dev           # dev server against a real backend
pnpm dev:mock      # dev server against the in-memory mock backend
pnpm check         # svelte-check (types)
pnpm lint          # eslint (typescript-eslint + eslint-plugin-svelte)
pnpm test          # vitest (unit and jsdom component tests)
pnpm build         # static site into build/
pnpm build:mock    # same, with the mock backend baked in
pnpm smoke         # build the mock site into build-mock/ and drive it in headless Chrome
pnpm smoke:real    # build against $OCHNA_URL and drive headless Chrome against a RUNNING real server (e2e/real.mjs)
pnpm smoke:real:boot  # boot PostgreSQL + ochna-server, then run smoke:real and gate 3 (e2e/run-real.sh)
pnpm smoke:gate3   # roadmap exit gate 3 in headless Chrome against the mock backend (e2e/gate3.mjs)
pnpm smoke:gate3:real  # the same against a RUNNING real server (needs an empty database, see below)
pnpm preview       # serve build/ locally
```

Run against a real backend with `VITE_OCHNA_URL=http://localhost:8080 pnpm dev`.
In production the static files in `build/` can be served by any web server; unknown
paths must fall back to `index.html`. Remember that `VITE_*` variables are baked in
at build time.

## Configuration

| Variable           | Default                 | Meaning                                                              |
| ------------------ | ----------------------- | -------------------------------------------------------------------- |
| `VITE_OCHNA_URL`   | `http://localhost:8080` | Backend base URL                                                     |
| `VITE_OCHNA_MOCK`  | unset                   | `1` uses the in-memory mock (build time); no server needed          |
| `OCHNA_BUILD_DIR`  | `build`                 | Output directory of `vite build` (the smoke test uses `build-mock`)  |

See `.env.example`. A plain production build does not contain the mock code or the
demo credentials (checked by grepping `build/`).

The backend must allow cross-origin requests from wherever the admin is served
(CORS), unless a reverse proxy puts both on one origin.

## Mock mode

Mock mode replaces `fetch` with `src/lib/mock/backend.ts`, an in-memory backend that
implements the Phase 0 and Phase 1 contract, including errors: login with throttling
(429 plus `Retry-After`), refresh-token rotation and reuse revocation, 401
`token_expired`, items with the full filter language, sort, `fields`, `total_count`,
the permission engine (field allow-list, filter, validation, presets, `public` role),
roles, users, API tokens and the schema/migration endpoints. State lives in memory and
resets on page reload.

Ways to turn it on:

- `pnpm dev:mock`, or `VITE_OCHNA_MOCK=1 pnpm build` (`pnpm build:mock`): always on.
- Dev server only: add `?mock=1` to any URL. It sticks for the browser session
  (sessionStorage); `?mock=0` turns it off. Plain production builds ignore the flag.

Demo accounts (also shown on the login page in mock mode):

| Email                 | Password       | Role          |
| --------------------- | -------------- | ------------- |
| `admin@example.com`   | `ochna-admin`  | Administrator |
| `editor@example.com`  | `ochna-editor` | Editor (restricted fields and filter) |

Seed data: `articles` (57 items), `tags` (5 items), two roles, a `public` role with read
access to published articles. The review screens have their own mock engine
(`src/lib/mock/changesets.ts`): the planner classes, the decision by autonomy level, designated
approvers, separation of duties, daily agent budgets, undo and the activity trail, plus the slice of
`/mcp` the agent panel uses. Extra demo accounts: `reviewer@example.com` / `ochna-reviewer` (not an
administrator, may approve change sets up to `destructive`) and the Editor's demo agent, whose token
the panel offers as "Use the demo token".

Dev helpers in the mock bar under the header: "Simulate remote change" (bumps the schema
version to see the change banner) and "Expire access token" (the next request gets
401 `token_expired`, to watch the silent refresh). Collection names starting with
`demo_rewrite_` or `demo_destructive_` get an extra rewrite or destructive plan step.

### Smoke test

`pnpm smoke` builds the mock site and drives it with `playwright-core` and the system
Chrome (`/usr/bin/google-chrome`, or set `CHROME_PATH`) through login, throttling,
paging, sort, filter builder and JSON, search, create with server error mapping,
edit/delete, bulk delete, permission matrix save, users, tokens, refresh after
expiry, the mobile menu, dark scheme and sign out. It fails on any console error.
Screenshots go to `/tmp/ochna-admin-shots`.

### Real-server e2e

The mock is only as good as its author's reading of `docs/api-phase1.md`. `e2e/real.mjs` drives the same headless
Chrome through the admin against a real `ochna-server` and PostgreSQL, with no mock involved: sign in and the 429
countdown, the collection builder (every field type, duplicate name), items (create with server error mapping,
edit sending only changed fields, delete, bulk delete, page size, sort, filter builder and JSON filters for many
operators, search), roles and permissions (field allow-list, row filter, validation, preset, `public` role,
`role_exists`, `role_in_use`), users (weak password, invited, suspended cannot sign in, role change, delete), API tokens
(the secret is used with `curl`, expiry, revoke), a second browser session for a restricted user (what it can and
cannot read, write and delete, `field_not_allowed`, `validation_failed`, a created row outside the read filter), a role
without app access, silent refresh after the access token expired, a reload restoring the session, refresh-token reuse
revoking the session, and sign out revoking the refresh token. It fails on any console error.

```sh
cd admin
pnpm smoke:real:boot        # one command: postgres (crates/scripts/test-pg.sh) + server + build + browser
```

`e2e/run-real.sh` starts a throw-away PostgreSQL 16 (port 5441, `/tmp/ochna-pg-realE2E`, no docker), creates a fresh
database, builds and starts `ochna-server` with an administrator, CORS for the admin origin, a **6 second** access token
lifetime (so the refresh path is exercised for real) and a short login throttle, runs `pnpm smoke:real`, then stops the
server and PostgreSQL (`REAL_KEEP=1` keeps PostgreSQL). Useful variables: `REAL_PG_PORT`, `REAL_PG_DIR`, `REAL_PG_SOCK`,
`REAL_SERVER_PORT`, `REAL_ADMIN_PORT`, `OCHNA_SERVER_BIN` (skip `cargo build`), `CARGO_TARGET_DIR`.

To run against a server you started yourself (it must allow the CORS origin `http://127.0.0.1:$REAL_ADMIN_PORT`, default
5180, and should use `OCHNA_ACCESS_TOKEN_TTL_SECS` of 30 or less):

```sh
OCHNA_URL=http://127.0.0.1:8080 OCHNA_ADMIN_EMAIL=... OCHNA_ADMIN_PASSWORD=... \
REAL_ACCESS_TTL_SECS=6 REAL_LOGIN_MAX_FAILURES=3 pnpm smoke:real
```

It creates its own `articles` collection, roles and users, so use an empty database. Screenshots go to
`/tmp/ochna-admin-real-shots` (`REAL_SHOTS`).

### Exit gate 3 e2e

`e2e/gate3.mjs` automates the acceptance procedure of roadmap exit gate 3 in headless Chrome: an Editor (no
administrator rights) asks the agent panel for a new text field `subtitle` on `articles`; the scripted agent proposes it
over `/mcp`; the Editor sees the change set waiting (and the budget meter move) but cannot approve it; a **Reviewer who is
not an administrator** (role with `approve_change_sets` = `destructive`) filters the list, reads the plain-language summary and
risk class `instant`, and approves; the field shows in the content form; undo from the same review screen removes it. It
also checks the phone layout and fails on any console error. `GATE3_MODE=mock` (default, `pnpm smoke:gate3`) runs against
the fake backend. `GATE3_MODE=real` (`pnpm smoke:gate3:real`, also the last step of `pnpm smoke:real:boot`, on its own fresh
database) sets up the roles, people, agent and agent token through the real REST API as the bootstrapped administrator,
and additionally checks, with `curl`, that the new field is in the REST schema and an item with it can be written and read
back, in GraphQL (`articles_list`) and in SOAP (`list_articles` and the WSDL), and that after the undo all of them
drop it again. Screenshots go to `/tmp/ochna-agentui-shots` (`GATE3_SHOTS`).

## Review screens and the agent panel

Phase 3, roadmap exit gate 3 (`docs/roadmap.md`, `docs/mcp.md`). Everything here goes through the same REST and
`/mcp` endpoints as any other client; the admin has no private route to the schema.

- **Change sets** (`/change-sets`): the list, with filters for status, risk class, person and agent. People who may
  approve see every set; everyone else sees their own and their agents'. Each set opens a **review screen**
  (`/change-sets/{id}`): a plain-language summary per operation (`src/lib/changesets/summary.ts`, unit tested), the
  risk class and what it means, why it waits for a person, a collapsible preview of the technical steps, the activity
  trail, and **Approve and apply**, **Reject** and **Undo this change**. A button the person may not use is disabled with the
  reason next to it (for example: you proposed this, or your agent did, so someone else has to review it); the
  server decides, the screen only shows `abilities` it received. Approving and undoing refresh the live schema, so
  the content form shows or drops the field at once.
- **Agent panel** (`/agent`): the signed-in person's agents (`GET /agents/mine`), their autonomy level and today's
  budgets, and a conversation. The agent runs outside Ochna and acts through `/mcp` with its **agent token**, which an
  administrator mints once; the panel keeps it in `sessionStorage` for the tab and sends it only to `/mcp`.
  What turns a message into MCP calls is an `AgentRunner` (`src/lib/agent/runner.ts`):
  - `ScriptedAgentRunner` (the default): no model, no key. It understands requests such as "add a text field called
    subtitle to articles", calls `describe_collection` and `propose_changes` on the real endpoint and says honestly
    that the change is not live until a reviewer approves it. It is what mock mode, unit tests and the e2e use.
  - `McpHttpRunner`: a tool-using loop for real use. The model comes from you as a `ModelAdapter` (for example a call to
    your own backend that holds the API key); `setRunner()` plugs it in from your own build. Nothing in this
    repository embeds a model, a key or a vendor SDK, and no such adapter has been tested against a live model.
  Refusals (budget spent: `429 agent_budget_exceeded`, token rejected, paused agent) are shown as such, not as a
  failed conversation.

## Authentication

- The access token (JWT) is kept **in memory only**.
- The refresh token is kept in `localStorage` so that a reload does not sign the user
  out; if storage is unavailable it falls back to memory. Trade-off: an XSS bug could
  read it, which is why the server rotates refresh tokens on every use and revokes the
  whole session when one is reused. Storage wins over memory when both exist, because
  another tab may have rotated the token.
- On 401 `token_expired` the client refreshes once (single flight, shared by parallel
  requests) and retries. A rejected refresh clears the session and returns the user to
  `/login?next=...`.
- At start the app calls `GET /users/me` to restore the session.

## Layout

```
src/lib/api/          typed client (auth, refresh, 429), wire types, errors, token store
src/lib/mock/         in-memory backend: query language, schema planner, seed, permission engine
src/lib/filter/       filter tree model: JSON <-> tree, operators per type, limits
src/lib/items/        form generation and validation, list query state
src/lib/permissions.ts permission matrix model (field/filter/preset helpers)
src/lib/nav.ts        safe `next` redirects, active-path logic
src/lib/stores/       auth, live schema/health polling (runes)
src/lib/components/   FilterBuilder, ItemForm, FieldInput, PermissionEditor, ConfirmDialog, ...
src/lib/styles/       design tokens and base CSS
src/routes/           pages
e2e/smoke.mjs         headless browser smoke test against the mock build
```

Note: SvelteKit 3 removed the `$lib` alias, so internal imports use the `#lib/*`
subpath import declared in `package.json` (with explicit file extensions).
Config lives in `vite.config.ts`; there is no `svelte.config.js`.

## Accessibility and layout

Skip link, landmarks, labelled controls, `aria-invalid` plus described-by on field
errors, focus moved to the first invalid field, native `<dialog>` for confirmations,
visible focus, and tables that scroll inside their wrapper. The sidebar collapses to a
menu button on narrow screens. Colours follow `prefers-color-scheme`.

## Deviations from `docs/api-phase1.md`

- "Not empty" is a UI-only operator sent as `{"_empty": false}`.
- When a role may not read some columns, the list page retries with `fields=*` after a
  `field_not_allowed` response and hides the unreadable columns. Text search is an `_icontains` over
  every string/text field; fields the server refuses (`field_not_allowed`, `details.field`) are dropped
  from the search and the request is repeated.
- There is no "my permissions" endpoint, so a restricted user's forms offer every field; a write to a field
  outside the allow-list comes back as `403 field_not_allowed` and is shown on that field.
- A row created outside the creator's read filter cannot be read back (`404` on the edit page): the page then says
  it was created instead of "not found".
- A bigint beyond 2^53 is sent as a JSON number through `JSON.rawJSON` (the server rejects strings for item data;
  filter operands may be strings). Reading is still limited by `JSON.parse`: such a value is shown rounded.
- The mock mirrors the documented errors, but it is not the real engine; filter
  semantics for edge cases (collation, timestamp precision) can differ from Postgres.
