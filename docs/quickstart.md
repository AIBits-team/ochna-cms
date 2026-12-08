# Quickstart: from zero to a running CMS

This walks you from a fresh checkout to a running Ochna server with a content model, items,
public read access, the OpenAPI document, the admin UI and the JavaScript SDK. It takes about
15 minutes, most of it the first Rust build.

Every command here was run against a real build of this repository (PostgreSQL 16, the
release binary, Node 22, pnpm 10), except the Docker-based ones (step 2 option A and the
optional container section), which were written on a machine without a Docker daemon.
Output shown is abbreviated; ids and timestamps will differ.

> Status: pre-alpha. Ochna is not released, the API can still change, and nothing here is
> hardened for production. See [configuration](configuration.md) before exposing a server.

## 1. Prerequisites

| Tool | Version | Needed for |
| ---- | ------- | ---------- |
| Rust (via [rustup](https://rustup.rs)) | stable, 1.94 or newer | building the server |
| PostgreSQL | **16** | storing everything (Docker, or local binaries) |
| `curl` and [`jq`](https://jqlang.org) | any | the API examples (`jq` only extracts the token; see the note in step 5 if you have none) |
| Node.js and [pnpm](https://pnpm.io) | Node 22, pnpm 10 | the admin UI and the JS SDK (steps 11 and 12) |
| [just](https://github.com/casey/just) | any | optional shortcuts (`cargo install --locked just`) |

You do not need NATS or Valkey: the server only talks to PostgreSQL today.

```sh
git clone https://github.com/AIBits-team/ochna-cms.git && cd ochna-cms
```

## 2. Start PostgreSQL 16

Pick one of the two options. Both give the same connection URL, so the rest of the guide
works with either.

**Option A: Docker Compose**

```sh
docker compose -f infra/docker-compose.yml up -d --wait   # or: just dev-up
```

This starts only `postgres` (user `ochna`, password `ochna`, database `ochna`, published on
`127.0.0.1:5432`). Stop it later with `docker compose -f infra/docker-compose.yml down`.

**Option B: no Docker, local PostgreSQL 16 binaries**

You need the server binaries (`initdb`, `pg_ctl`, `postgres`, `psql`, `createdb`), for example
the `postgresql-16` package on Debian/Ubuntu (they live in `/usr/lib/postgresql/16/bin`).

```sh
infra/dev-postgres.sh start      # or: just dev-pg-start
```

```text
Initialising PostgreSQL 16 cluster in /var/tmp/ochna-dev-postgres/data ...
PostgreSQL started on 127.0.0.1:5432.
Created database 'ochna'.
URL: postgres://ochna@127.0.0.1:5432/ochna
```

The script creates a throw-away cluster with `trust` authentication, listening on
`127.0.0.1` only (when run as root it uses the `postgres` system user, since PostgreSQL
refuses to run as root). The data lives under `.dev/postgres` in the repository, or
`/var/tmp/ochna-dev-postgres` when run as root. Useful variants: `OCHNA_PG_PORT=5433
infra/dev-postgres.sh start` to avoid a port clash, `infra/dev-postgres.sh stop`, and
`infra/dev-postgres.sh destroy` to delete the cluster. See the script header for all
options.

The integration tests use a similar helper, `crates/scripts/test-pg.sh` (user `postgres`,
database `ochna_test`, port 5433, data in `/tmp/ochna-pg`). It also works for this guide if you
prefer it: `crates/scripts/test-pg.sh start`, then use the URL it prints
(`crates/scripts/test-pg.sh url`) as `DATABASE_URL` below. Override `PGPORT`, `PGDATA_DIR` and
`PGSOCKDIR` to run a second cluster.

Whatever you chose, the server reads the database location from `DATABASE_URL`:

```sh
export DATABASE_URL=postgres://ochna:ochna@127.0.0.1:5432/ochna
```

(With `dev-postgres.sh` the password is ignored because of `trust` authentication.)

## 3. Configure and run the server

The server is configured through environment variables only
(full list: [configuration.md](configuration.md)). Four matter now:

```sh
# Signing key for access tokens, at least 32 bytes. Generate one and keep it: if it changes,
# every issued session ends.
export OCHNA_JWT_SECRET="$(head -c 48 /dev/urandom | base64 | tr -d '\n')"

# The first administrator, created at startup only when the database has no users yet.
export OCHNA_ADMIN_EMAIL=admin@example.com
export OCHNA_ADMIN_PASSWORD='change-me-please-123'   # at least 10 characters

# Browser origins allowed to call the API: the admin dev server (step 11). Optional for curl.
export OCHNA_CORS_ORIGINS=http://localhost:5173
```

Build and start it (the first build compiles all dependencies and takes a few minutes):

```sh
cargo run --release -p ochna-server
```

Leave it running and open a second terminal for the rest (repeat the `export` lines there if
you use a new shell, or `export` them in a file you `source`). You should see:

```text
INFO ochna_auth::migrate: applied ochna-auth migrations steps=["0001_roles_users", "0002_permissions", "0003_tokens"]
INFO ochna_auth::sessions: bootstrapped first administrator user_id=...
INFO ochna_server: created the first administrator email=admin@example.com
INFO ochna_schema::service: schema snapshot loaded version=0 collections=0
INFO ochna_schema::sync: schema listener connected channel="ochna_schema"
INFO ochna_server: ochna-server listening bind=127.0.0.1:8080 node_id=node-... version=0
```

The server creates its own tables at startup (no separate migration step). It listens on
`127.0.0.1:8080` (`OCHNA_BIND` changes it).

Shortcut for local development: `just run` starts the server in development mode (a random
signing key, any CORS origin, administrator `admin@example.com` / `change-me-please-123`)
without the exports above. That is `OCHNA_DEV_INSECURE=1`, never for production.

Check it is alive (`/health` is open and does not touch the database; `/ready` does):

```sh
export API=http://localhost:8080
curl -s $API/health      # {"status":"ok"}
curl -s $API/ready       # {"node_id":"node-...","status":"ready","version":0}
```

`version` is the schema version: 0 on an empty database, +1 for every schema change.

## 4. Log in

```sh
TOKEN=$(curl -s $API/auth/login -H 'content-type: application/json' \
  -d "{\"email\":\"$OCHNA_ADMIN_EMAIL\",\"password\":\"$OCHNA_ADMIN_PASSWORD\"}" | jq -r .data.access_token)
curl -s $API/users/me -H "authorization: Bearer $TOKEN"
```

```json
{"data":{"admin":true,"app_access":true,"email":"admin@example.com","first_name":null,"id":"...","last_name":null,"role":{"id":"...","name":"Administrator"}}}
```

The access token is a JWT valid for 15 minutes; the login response also carries a
`refresh_token` (`POST /auth/refresh`). When a request answers `401 token_expired`, log in
again or refresh. Without `jq`, read `data.access_token` from the login response by hand.

A wrong password answers `401 invalid_credentials`, and repeated failures are throttled
(`429 too_many_attempts` with a `Retry-After` header).

## 5. Create a collection

A collection is a content type. Ochna creates a real PostgreSQL table (`c_article`) for it, and
the change is live immediately (other nodes pick it up within milliseconds).

```sh
curl -s -X POST $API/schema/collections -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{
    "name": "article",
    "fields": [
      {"name": "title",     "type": "string",  "nullable": false},
      {"name": "body",      "type": "text"},
      {"name": "views",     "type": "integer", "nullable": false, "default": 0},
      {"name": "published", "type": "boolean", "nullable": false, "default": false}
    ]
  }' | jq -c '{applied, version, class, operations: [.operations[].kind]}'
```

```json
{"applied":true,"version":1,"class":"instant","operations":["create_table"]}
```

Field types: `string`, `text`, `integer`, `bigint`, `boolean`, `decimal`, `timestamp`, `uuid`,
`json`. Every collection also gets `id`, `created_at` and `updated_at`. Add `?dry_run=true` to any
schema change to see the planned SQL without running it; changes that can lose data or rewrite
a table need `"confirm": true` (details in [api-phase0.md](api-phase0.md)).

List what exists with `curl -s $API/schema -H "authorization: Bearer $TOKEN"`.

## 6. Add items

One object, or an array of up to 1000 (all or nothing):

```sh
curl -s -X POST $API/items/article -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  -d '{"title":"Hello Ochna","body":"My first article","published":true}'

curl -s -X POST $API/items/article -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  -d '[{"title":"A draft","views":3},{"title":"Another post","published":true,"views":42}]' \
  | jq -c '.data[] | {title, published, views}'
```

```json
{"data":{"body":"My first article","created_at":"2026-12-07T06:59:09.671686Z","id":"53fd6c3f-...","published":true,"title":"Hello Ochna","updated_at":"2026-12-07T06:59:09.671686Z","views":0}}
{"title":"A draft","published":false,"views":3}
{"title":"Another post","published":true,"views":42}
```

Omitted fields take their default (`views` 0, `published` false). An unknown field is
`422 unknown_field`, a missing required one `422 missing_field`.

## 7. Make the published articles public

Nothing is public by default. An anonymous request is governed by the **Public** role:

```sh
curl -s -i $API/items/article | sed -n '1p;$p'
```

```text
HTTP/1.1 401 Unauthorized
{"error":{"code":"unauthenticated","message":"authentication required"}}
```

Give Public read access to `title`, `body` and `views` of published articles only. A permission
is a collection, an action (`create`, `read`, `update`, `delete`), an optional field allow-list
and an optional row filter. This call **replaces** the role's whole permission list:

```sh
curl -s -X PUT $API/roles/public/permissions -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '[
    {"collection":"article","action":"read",
     "fields":["title","body","views"],
     "filter":{"published":{"_eq":true}}}
  ]' | jq -c '.data[] | {collection, action, fields, filter}'
```

```json
{"collection":"article","action":"read","fields":["title","body","views"],"filter":{"published":{"_eq":true}}}
```

Now an unauthenticated request works, and only sees what the permission allows (the draft is
invisible, `published` is not readable; `id`, `created_at` and `updated_at` are always returned):

```sh
curl -s $API/items/article | jq -c '.data[] | {title, views}'
```

```json
{"title":"Another post","views":42}
{"title":"Hello Ochna","views":0}
```

Writing without a login is still refused: `curl -s -X POST $API/items/article ...` answers `401`.
Roles, users and the permission model are described in [api-phase1.md](api-phase1.md).

## 8. Query

`GET /items/{collection}` takes `fields`, `filter` (JSON, see
[api-phase1.md](api-phase1.md)), `sort` (leading `-` is descending), `limit` (default 100, at
most 1000), `offset` and `meta=total_count`. `curl -G --data-urlencode` takes care of encoding:

```sh
curl -s -G $API/items/article \
  --data-urlencode 'fields=title,views' \
  --data-urlencode 'filter={"views":{"_gte":10}}' \
  --data-urlencode 'sort=-views' \
  --data-urlencode 'limit=1' \
  --data-urlencode 'meta=total_count'
```

```json
{"data":[{"title":"Another post","views":42}],"meta":{"total_count":1}}
```

(Anonymously, as in step 7. With the administrator token you would also see the draft.)
Asking an anonymous caller for a field the role may not read, such as `fields=published`, is
`403 field_not_allowed`.

Update and delete one item, as the administrator:

```sh
ID=$(curl -s -G $API/items/article -H "authorization: Bearer $TOKEN" \
  --data-urlencode 'fields=id' --data-urlencode 'filter={"title":"A draft"}' | jq -r '.data[0].id')
curl -s -X PATCH $API/items/article/$ID -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"published":true}' | jq -c '.data | {title, published}'
curl -s -i -X DELETE $API/items/article/$ID -H "authorization: Bearer $TOKEN" | head -1
```

```text
{"title":"A draft","published":true}
HTTP/1.1 204 No Content
```

Evolve the schema: add a field (instant) and look at what a destructive change would do
before confirming it:

```sh
curl -s -X POST $API/schema/collections/article/fields -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"name":"slug","type":"string","unique":true}' \
  | jq -c '{applied, version, class}'
curl -s -X DELETE "$API/schema/collections/article/fields/slug?dry_run=true" \
  -H "authorization: Bearer $TOKEN" | jq -c '{applied, dry_run, class, sql: .operations[].sql}'
```

```json
{"applied":true,"version":2,"class":"instant"}
{"applied":false,"dry_run":true,"class":"destructive","sql":["ALTER TABLE \"c_article\" DROP COLUMN \"slug\""]}
```

## 9. Create an API token

For scripts and servers, use a long-lived API token instead of a password. It acts with the
role of its owner and its secret is shown **only once**:

```sh
OCHNA_TOKEN=$(curl -s -X POST $API/tokens -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"name":"quickstart"}' | jq -r .data.token)
echo "${OCHNA_TOKEN:0:14}..."
curl -s $API/schema -H "authorization: Bearer $OCHNA_TOKEN" | jq -c '{version, collections: [.collections[].name]}'
```

```text
ochna_pat_VsFI...
{"version":2,"collections":["article"]}
```

Tokens can be listed (`GET /tokens`) and revoked (`DELETE /tokens/{id}`).

## 10. The OpenAPI document

```sh
curl -s $API/openapi.json -H "authorization: Bearer $OCHNA_TOKEN" | jq -c '{openapi, title: .info.title, paths: (.paths | keys)}'
```

```json
{"openapi":"3.1.0","title":"Ochna CMS API","paths":["/auth/login","/auth/logout","/auth/refresh","/health","/items/article","/items/article/{id}","/ready","/users/me"]}
```

It is generated from the live schema (a collection created a moment ago is already in it),
describes the item routes and the auth endpoints, and has the same access rule as `GET /schema`:
it needs a login, so a browser tool that loads it must send the `Authorization` header. Save it
with `curl -s $API/openapi.json -H "authorization: Bearer $OCHNA_TOKEN" -o openapi.json` and
open that file in any OpenAPI viewer or code generator. Administration endpoints are not in it;
they are documented in [api-phase1.md](api-phase1.md).

## 11. Run the admin UI

The admin is a static single-page app in `admin/` (Svelte 5 + SvelteKit). The server does not
serve it today; you run it separately.

**Against your server** (the server from step 3 must be running with
`OCHNA_CORS_ORIGINS=http://localhost:5173`, or in development mode):

```sh
cd admin
pnpm install --frozen-lockfile
pnpm dev                       # http://localhost:5173
```

It talks to `http://localhost:8080` by default; point it elsewhere with
`VITE_OCHNA_URL=http://host:port pnpm dev` (the value is baked in at build time). Open
<http://localhost:5173>, sign in with the administrator from step 3 and you will see the
`article` collection: browse and edit items, build collections, manage roles and the
permission matrix, users and API tokens.

**Mock mode, with no server and no database** (good for a first look at the UI). Stop the
other dev server first: Vite allows one per project.

```sh
cd admin
pnpm dev:mock                  # http://localhost:5173, or: just admin-mock
```

Everything runs against an in-memory fake backend that resets on reload. Demo accounts (also
shown on the login page):

| Email | Password | Role |
| ----- | -------- | ---- |
| `admin@example.com` | `ochna-admin` | Administrator |
| `editor@example.com` | `ochna-editor` | Editor (restricted fields and rows) |

To build the static site for deployment: `pnpm build` writes `admin/build/`, which any web
server can host (unknown paths must fall back to `index.html`). See `admin/README.md`.

## 12. Use the JavaScript SDK

`@ochna/client` lives in `sdks/js`. It is not published to npm yet, so build it and link it
into your project:

```sh
(cd sdks/js && pnpm install --frozen-lockfile && pnpm run build)   # or: just sdk-build

mkdir ~/ochna-demo && cd ~/ochna-demo
pnpm init
pnpm add link:/absolute/path/to/ochna-cms/sdks/js
```

Optional: generate types from your running schema (`OCHNA_TOKEN` is the API token from step 9):

```sh
export OCHNA_URL=http://localhost:8080
pnpm exec ochna codegen --out ochna.generated.ts
```

```text
wrote ochna.generated.ts (schema version 2, 1 collection)
```

It writes `Article`, `ArticleCreate`, `ArticleUpdate` and a `Collections` type to pass to
`createClient<Collections>()`. Then a script, `hello.mjs`:

```js
import { createClient } from '@ochna/client';

const ochna = createClient({
  url: 'http://localhost:8080',
  token: process.env.OCHNA_TOKEN // the API token from step 9
});

const articles = ochna.items('article');
const created = await articles.create({ title: 'From the SDK', published: true });
console.log('created', created.id);

const page = await articles.page({
  fields: ['title', 'views'],
  filter: { published: true },
  sort: ['-views'],
  limit: 5
});
console.log(page.meta.total_count, page.data);
```

```sh
node hello.mjs
```

```text
created 40b007b6-0a02-40a2-9fd0-e1e66bc5e3e7
3 [
  { title: 'Another post', views: 42 },
  { title: 'From the SDK', views: 0 },
  { title: 'Hello Ochna', views: 0 }
]
```

The SDK also logs in with email and password (`ochna.auth.login`), refreshes tokens, and
builds typed filters. See [sdks/js/README.md](../sdks/js/README.md).

## 13. Stop everything

Press Ctrl-C in the server terminal (it shuts down gracefully), then stop PostgreSQL:

```sh
docker compose -f infra/docker-compose.yml down      # option A; add -v to delete the data
infra/dev-postgres.sh stop                           # option B; `destroy` deletes the data
```

To start over with an empty database, delete the data as above, or `just db-reset`
(drops and recreates the `ochna` database; the server creates its tables on the next start).

## Run the server in a container (optional)

If you have Docker, `just dev-up-app` (that is `docker compose -f infra/docker-compose.yml
--profile app up -d --build --wait`) builds the image from [`infra/Dockerfile`](../infra/Dockerfile)
and starts it next to PostgreSQL on `http://127.0.0.1:8080`, in development mode with the
administrator `admin@example.com` / `change-me-please-123`. Override them with the `OCHNA_*`
variables, and set a real `OCHNA_JWT_SECRET` and `OCHNA_DEV_INSECURE=0` for anything but a
local try-out. The image contains the server only, not the admin UI; use step 11 for that.

Caveat: this container path was written without a Docker daemon available, so the image build
and the compose `app` profile were checked by linting and by running the build steps by hand,
not end to end. If it fails for you, please open an issue. Details in
[configuration.md](configuration.md#container-image).

## Troubleshooting

| Symptom | Cause and fix |
| ------- | ------------- |
| `OCHNA_JWT_SECRET is required` | Set it (at least 32 bytes), or use `OCHNA_DEV_INSECURE=1` for local development. |
| `DATABASE_URL is required` | `export DATABASE_URL=...` from step 2 in the shell that starts the server. |
| `Address already in use` | Something else holds port 8080. Set `OCHNA_BIND=127.0.0.1:8081`, and `VITE_OCHNA_URL` for the admin. |
| Connection refused or timeout to PostgreSQL | Is it running (`docker compose ps`, `infra/dev-postgres.sh status`)? Is it the same port as in `DATABASE_URL`? |
| `error with configuration: ... tls` or `certificate verify failed` with `sslmode=verify-full` | The server's certificate is not trusted by this machine. Install the CA into the system store or pass `sslrootcert=/path/ca.pem`; use `sslmode=require` to encrypt without verifying. |
| Admin shows a network error or `CORS` in the browser console | Start the server with `OCHNA_CORS_ORIGINS=http://localhost:5173` (the exact origin of the admin, no path), or use `OCHNA_DEV_INSECURE=1`. |
| `401 token_expired` | The 15 minute access token ended; log in again or `POST /auth/refresh`. |
| `403 forbidden` / `401 unauthenticated` on `/items/...` | The role has no permission for that collection and action: step 7. |
| `Found another Vite dev process for this project` | Vite allows one dev server per project; stop the other `pnpm dev`. |
