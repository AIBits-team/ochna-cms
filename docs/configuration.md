# Configuration

`ochna-server` is configured **only through environment variables**; there is no config file
and no command line option. Values are read once at startup, so changing one means restarting
the server. The defaults below were checked against the code:
`crates/ochna-core/src/config.rs` (database, bind address, node, sync),
`crates/ochna-server/src/config.rs` (secrets mode, CORS, body limit, first administrator),
`crates/ochna-soap/src/config.rs` (SOAP adapter) and
`crates/ochna-auth/src/config.rs` (tokens, login throttling).

A value that cannot be parsed (for example a non-number where a number is expected) stops the
server at startup with a `configuration error` naming the variable. Unknown `OCHNA_*`
variables are ignored silently, so a typo falls back to the default: check the spelling.

For a first run you only need `DATABASE_URL` and either `OCHNA_JWT_SECRET` or
`OCHNA_DEV_INSECURE=1`; see [quickstart.md](quickstart.md).

## Server

### Database and node

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `DATABASE_URL` | **required** | PostgreSQL 16 connection URL, for example `postgres://user:pass@host:5432/dbname`. A Unix socket works too: `postgres://user@localhost/dbname?host=/path/to/socket/dir&port=5432`. TLS to the database is supported (rustls; the server trusts the operating system's certificate store): add `?sslmode=require` (encrypt) or `sslmode=verify-full` (encrypt and verify the server certificate), and `sslrootcert=/path/ca.pem` for a private CA. `sslmode=require` was checked against a local PostgreSQL 16 with `ssl=on`; `verify-full` follows sqlx's documented behaviour but has not been run here. The server creates and migrates its own tables at startup (`ochna_*` tables plus one `c_<collection>` table per collection), so the user needs permission to create tables. |
| `OCHNA_BIND` | `127.0.0.1:8080` | Listen address, `ip:port`. A host name is not accepted. Use `0.0.0.0:8080` in a container (the Docker image sets it). The default is reachable from the local machine only. |
| `OCHNA_NODE_ID` | random, `node-` plus 8 hex digits | Label of this node, reported in `/ready` and in schema responses. Set a stable value when you run several nodes against one database and want to tell them apart. |
| `OCHNA_DB_MAX_CONNECTIONS` | `10` | Size of the PostgreSQL connection pool. |
| `OCHNA_SYNC_DEBOUNCE_MS` | `100` | After a schema change notification (`LISTEN/NOTIFY`), wait this long to coalesce further notifications before reloading the schema snapshot. |
| `OCHNA_SYNC_POLL_MS` | `5000` | Fallback: how often a node checks the schema version in the database in case a notification was missed. |
| `OCHNA_SCHEMA_LEASE_MS` | `1000` | Schema freshness lease ([ADR-016](adr/016-resilience.md)): a request that finds the node's last comparison of its schema version with the database's older than this makes the comparison first (one cheap `SELECT`), and reloads the schema if it is behind. This is what keeps a node that was frozen, or lost a notification, from serving an old schema. `0` turns the check off (the notification and the poll remain). |
| `OCHNA_DB_ACQUIRE_TIMEOUT_MS` | `5000` | Longest a request waits for a pooled connection; after that it answers `503 database_unavailable`. Must be greater than 0. |
| `OCHNA_DB_CONNECT_WAIT_SECS` | `30` | How long a starting node keeps retrying while the database cannot be reached before it exits. `0`: fail at once. |

### Flex service database

Flex collections (`"mode": "flex"`, [flex.md](flex.md), [ADR-008](adr/008-flex-eav-service.md)) are stored by the EAV engine
(`crates/ochna-flex`) in **its own PostgreSQL database**, separate from `DATABASE_URL`. Flex is **opt-in**: the server opens the
flex pool at startup only when `OCHNA_FLEX_DATABASE_URL` is set (an empty value counts as unset; the other `OCHNA_FLEX_*`
variables alone do not enable it, but are validated, with a startup error, once the URL is set). Without it, typed collections work
as always, creating a flex collection is `422 flex_not_configured`, and the items of an existing flex collection (registry shared
with a node that has flex) answer `503 flex_unavailable` on this node. The flex migrations are applied at startup
(`OCHNA_FLEX_MIGRATE`). All nodes of a deployment should be configured alike.

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_FLEX_DATABASE_URL` | unset (flex off) | URL of the flex database (TCP or Unix socket, see below). The role needs permission to create tables (`flex_*`) and to use `LISTEN`/`NOTIFY`. Do not point it at the main database: both use the `_sqlx_migrations` table with different migration histories. |
| `OCHNA_FLEX_DB_MAX_CONNECTIONS` | `10` | Pool size (at least 1). |
| `OCHNA_FLEX_REGISTRY_TTL_MS` | `5000` | How long a node serves reads from its cached attribute registry before reloading it. A registry change made through any node also clears the cache at once on nodes that run the registry listener (`FlexStore::listen`); writes never rely on the cache (they compare `schema_version` under a row lock). |
| `OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS` | `2000` | Longest a request waits for a flex connection before it answers `503 flex_unavailable`. Short on purpose. Must be greater than 0. |
| `OCHNA_FLEX_MIGRATE` | `true` | Apply the embedded flex migrations at connect time. `false` for a role without DDL rights, after an administrator ran them. |

Connecting over a **Unix domain socket** (fastest path when the flex database runs on the same host or
the socket directory is shared into the container; no TCP, and `peer` authentication needs no password):

| Form | Example |
| ---- | ------- |
| socket directory percent-encoded as the host | `postgres://flex@%2Fvar%2Frun%2Fpostgresql:5432/flex` |
| `host` parameter (give some host before the path when the URL has a user: `user@/db` does not parse) | `postgres://flex@localhost/flex?host=/var/run/postgresql&port=5432` |
| no authority, user as a parameter | `postgres:///flex?host=/var/run/postgresql&port=5432&user=flex` |
| libpq style without `//` | `postgres:flex?host=/var/run/postgresql&user=flex` |

Things that trip people up, all verified against the test cluster: the socket file is
`<dir>/.s.PGSQL.<port>`, so the URL's **port must be the server's port** (default 5432) even though no
TCP is involved; a wrong port is a plain "No such file or directory". `~/.pgpass` is honoured. TLS works as for
`DATABASE_URL` (`sslmode=require` / `verify-full`), so TCP to a remote host can be encrypted; the Unix socket
needs no TLS. For `peer` authentication add a line such as
`local flex flex peer` to `pg_hba.conf` (the OS user running the server must be named like the role) and
omit the password from the URL.

### Authentication and secrets

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_JWT_SECRET` | **required** unless `OCHNA_DEV_INSECURE` | HMAC-SHA256 key that signs access tokens, **at least 32 bytes** (shorter is refused, also in development mode). Use random data, for example `head -c 48 /dev/urandom \| base64 \| tr -d '\n'`. All nodes of one deployment must share it. Changing it invalidates every access token. Refresh tokens and API tokens are stored in the database and are not affected. |
| `OCHNA_DEV_INSECURE` | unset (off) | `1`, `true`, `TRUE` or `yes` turns on development conveniences: if `OCHNA_JWT_SECRET` is empty or unset a random key is generated at each start (all sessions end on restart; a warning is logged), and CORS allows any origin unless `OCHNA_CORS_ORIGINS` is set. A secret that **is** set is always used. **Never enable in production.** Any other value (including `0`) is off. |
| `OCHNA_ADMIN_EMAIL`, `OCHNA_ADMIN_PASSWORD` | unset | If both are set, the first administrator is created at startup **only when the database has no users yet** (the check is idempotent, later restarts and changed values do nothing). Password: at least 10 characters. If only one is set, nothing is created and a warning is logged. Remove them from the environment after the first start if you do not want the password lying around. Without them there is no way to log in on a fresh database. |
| `OCHNA_ACCESS_TOKEN_TTL_SECS` | `900` (15 minutes) | Lifetime of an access token (JWT). Must be greater than 0. |
| `OCHNA_REFRESH_TOKEN_TTL_SECS` | `2592000` (30 days) | Lifetime of a refresh token. Must be greater than 0. |
| `OCHNA_JWT_REVALIDATE` | `false` | `1`, `true`, `TRUE` or `yes` re-reads the user and role from the database on every JWT-authenticated request, so suspending a user or changing their role takes effect at once instead of when the access token expires. Costs one query per request. Any other value is `false`. |
| `OCHNA_AGENT_TOKEN_TTL_SECS` | `86400` (24 hours) | Lifetime of an agent token (`ochna_agt_...`, [ADR-010](adr/010-agent-principals.md)) created without an explicit `expires_at`. Agent tokens are short-lived by default; an administrator can still give a token a later expiry when creating it. Must be greater than 0. Agent tokens are checked against the database on every request, so revoking one, pausing its agent or suspending its owner takes effect on the next request regardless of this value. |
| `OCHNA_LOGIN_MAX_FAILURES` | `5` | Failed logins allowed (per email and client address, counted in memory of each node) before throttling starts. |
| `OCHNA_LOGIN_BASE_DELAY_SECS` | `5` | First lockout after the limit is exceeded; it doubles with every further failure. During a lockout the API answers `429 too_many_attempts` with a `Retry-After` header. |
| `OCHNA_LOGIN_MAX_DELAY_SECS` | `900` (15 minutes) | Upper bound of the lockout. |

### HTTP

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_CORS_ORIGINS` | empty (no CORS headers); in `OCHNA_DEV_INSECURE` mode: any origin | Browser origins allowed to call the API: a comma separated list such as `https://admin.example.com,http://localhost:5173` (scheme, host and port only, a trailing `/` is ignored), or `*` for any origin. `*` cannot be combined with other entries. With no CORS headers a browser app on another origin cannot call the API (curl and servers are unaffected), which is right when the admin and the API share one origin behind a reverse proxy. |
| `OCHNA_BODY_LIMIT_BYTES` | `2097152` (2 MiB) | Largest accepted request body; bigger ones get `413 payload_too_large`. Must be a positive number. |
| `OCHNA_REQUEST_TIMEOUT_SECS` | `30` | Longest a request (REST, GraphQL, SOAP) may take; after that it is abandoned with `504 request_timeout` and, for a write, its outcome is unknown. `0`: no limit. The MCP endpoint streams and is not bounded. |
| `OCHNA_SHUTDOWN_GRACE_SECS` | `10` | After SIGTERM/SIGINT the server stops accepting connections and finishes the requests in flight; it exits after this many seconds even if some are still running. |

### GraphQL

`POST /graphql` is always mounted; see [graphql.md](graphql.md). Invalid values are a `configuration error` at startup.

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_GRAPHQL_MAX_DEPTH` | `10` | Deepest selection a query may have (introspection excluded); deeper is `query_too_deep`. |
| `OCHNA_GRAPHQL_MAX_COMPLEXITY` | `100000` | One point per selected field times the `limit` (default 100) of each enclosing list; more is `query_too_complex`. |
| `OCHNA_GRAPHQL_MAX_RELATION_ROWS` | `10000` | Most rows one batched one-to-many relation load may read before it fails with `limit_exceeded`. |
| `OCHNA_GRAPHQL_INTROSPECTION` | `app_access` | Who may use `__schema` / `__type`: `app_access` (authenticated roles with app access, and admins: those who may read `GET /schema`), `on` (everyone, anonymous included) or `off` (nobody). |
| `OCHNA_GRAPHQL_PLAYGROUND` | `false` | `1`, `true`, `yes` or `on` (any case) serves a GraphiQL page at `GET /graphql` (loaded from a CDN; for development). Otherwise `GET /graphql` is 404. |
| `OCHNA_GRAPHQL_INFER_RELATIONS` | `true` | Derive relation fields from `<collection>_id` uuid fields; `0`, `false`, `no` or `off` turns the derivation off. |
### SOAP adapter

The SOAP endpoint (`POST /soap`, `GET /soap?wsdl`, see [soap.md](soap.md)) is on by default. Parsing limits are checked
while the request is read, so an oversized or hostile document is refused before it is held in memory. Defaults are in
`crates/ochna-soap/src/config.rs`. A value that is not valid stops the server at startup.

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_SOAP_ENABLED` | `true` | `false`/`0`/`no` makes `/soap` answer `404 not_found`. REST is unaffected. |
| `OCHNA_SOAP_ENDPOINT_URL` | derived from the `Host` header of the WSDL request (`http://<host>/soap`) | Absolute `http(s)` URL written into the WSDL as the service address. Set it behind a TLS-terminating proxy or when the public host name differs from `Host`. |
| `OCHNA_SOAP_MAX_BODY_BYTES` | `1048576` (1 MiB) | Largest SOAP request body; larger ones get a `payload_too_large` fault (HTTP 413). Independent of `OCHNA_BODY_LIMIT_BYTES`, which covers the JSON routes. |
| `OCHNA_SOAP_MAX_DEPTH` | `64` | Deepest element nesting of a request (the envelope counts). At most 256. |
| `OCHNA_SOAP_MAX_ELEMENTS` | `50000` | Most elements in one request. |

### Content workflow scheduler

Scheduled publication and unpublication ([content-workflow.md](content-workflow.md)). Every node runs the task; items are
claimed with `FOR UPDATE SKIP LOCKED`, so running it on several nodes is safe and each item is published once.

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_SCHEDULER_INTERVAL_SECS` | `10` | Seconds between passes. `0` turns the scheduler off on this node. The interval is the scheduling granularity. |
| `OCHNA_SCHEDULER_BATCH` | `100` | Most items one transaction claims, 1 to 1000. A pass repeats until nothing is due. |

### MCP server

The MCP endpoint (`/mcp`, Streamable HTTP, see [mcp.md](mcp.md)) is on by default and read-only. It takes the same bearer
credentials as REST. Defaults are in `crates/ochna-mcp/src/options.rs`; a value that is not valid stops the server at
startup. The largest accepted request body is `OCHNA_BODY_LIMIT_BYTES`.

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_MCP_ENABLED` | `true` | `false`/`0`/`no`/`off` removes the `/mcp` route. |
| `OCHNA_MCP_ALLOW_ANONYMOUS` | `false` | `true` serves requests without a credential with the Public role's permissions (reads only, like anonymous REST). Default: no credential is `401` with `WWW-Authenticate: Bearer`. |
| `OCHNA_MCP_ALLOWED_HOSTS` | empty (no check) | Comma-separated `Host` values (`host` or `host:port`) accepted on `/mcp`, as DNS-rebinding protection; other hosts are refused. Set it when the server listens on localhost and anonymous access is on. |
| `OCHNA_MCP_MAX_RESULT_BYTES` | `65536` | Most bytes of one serialised tool result (at least 1024). Larger results are cut (long strings first, then trailing items) and say so with `truncated` and `notes`. |
| `OCHNA_MCP_MAX_VALUE_CHARS` | `4000` | Longest string value in a `search_items` result before it is cut (at least 64). |

### Omnichannel publishing

Publishing to Telegram, a Facebook Page and Mastodon (`/omni`, see [omni.md](omni.md) and
[ADR-014](adr/014-omni-publishing.md)) is **off until `OCHNA_OMNI_SECRET_KEY` is set**; without it `/omni/*` answers
`503 omni_disabled`. A value that is not valid stops the server at startup. Defaults are in
`crates/ochna-omni/src/config.rs`. Credentials of channels are never logged or returned.

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_OMNI_SECRET_KEY` | unset (publishing off) | The key that encrypts stored channel credentials (ChaCha20-Poly1305): 32 random bytes as base64 (`openssl rand -base64 32`) or 64 hex digits. Lose it and the stored credentials cannot be read. |
| `OCHNA_OMNI_SECRET_KEY_PREVIOUS` | empty | Comma-separated older keys that may still decrypt rows; at startup every row is re-encrypted with the current key, after which these can be removed (key rotation). |
| `OCHNA_OMNI_ENABLED` | `true` | `false`/`0`/`no`/`off` turns the feature off even when a key is set. |
| `OCHNA_OMNI_WORKER` | `true` | `false` serves the `/omni` routes on this node but does not run the delivery worker (some other node must). |
| `OCHNA_OMNI_POLL_SECS` | `5` | How often an idle worker looks for due deliveries; a post being approved wakes workers at once (`LISTEN/NOTIFY`). |
| `OCHNA_OMNI_LEASE_SECS` | `300` | How long a worker owns a delivery in state `sending`. After that the delivery is recovered as "outcome unknown". Keep it above `OCHNA_OMNI_REQUEST_TIMEOUT_SECS` plus the media download time. |
| `OCHNA_OMNI_CONCURRENCY` | `4` | Deliveries this node sends at the same time (one per channel at most). |
| `OCHNA_OMNI_MAX_ATTEMPTS` | `8` | Failed attempts before a delivery fails. Rate-limit answers and rejected credentials do not count. |
| `OCHNA_OMNI_BACKOFF_BASE_SECS` | `30` | First retry delay; it doubles with each failure, with +-20 % jitter. |
| `OCHNA_OMNI_BACKOFF_MAX_SECS` | `3600` | Longest retry delay (at least the base). |
| `OCHNA_OMNI_MAX_AGE_SECS` | `86400` | A delivery that is still not sent this long after its scheduled time fails as `expired`. |
| `OCHNA_OMNI_REQUEST_TIMEOUT_SECS` | `30` | Timeout of one call to a platform. |
| `OCHNA_OMNI_RATE_PER_MINUTE` | per platform | Default messages per minute per channel when a channel sets none. |
| `OCHNA_OMNI_MAX_MEDIA_BYTES` | `16777216` (16 MiB) | Largest image Ochna downloads to upload to Mastodon. |
| `OCHNA_OMNI_TELEGRAM_API_BASE` | `https://api.telegram.org` | Bot API base URL (tests and local mocks). |
| `OCHNA_OMNI_FACEBOOK_GRAPH_BASE` | `https://graph.facebook.com` | Graph API base URL. |
| `OCHNA_OMNI_FACEBOOK_API_VERSION` | `v25.0` | Graph API version used in paths. |
| `OCHNA_OMNI_ALLOW_INSECURE_URLS` | `false` | Allow `http://` and loopback/private addresses in the Mastodon instance URL and media URLs. For local mocks only; never in production (server-side request forgery). |

### Logging

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `RUST_LOG` | `info,sqlx=warn` | [`tracing` filter](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html), for example `RUST_LOG=debug` or `RUST_LOG=info,tower_http=debug` (the latter logs every HTTP request). Logs go to standard output in plain text. |

Signals: `SIGINT` (Ctrl-C) and `SIGTERM` stop the server gracefully.

### Endpoints for monitoring

| Path | Meaning |
| ---- | ------- |
| `GET /health` | Liveness: `200 {"status":"ok"}` while the process runs. Open, does not touch the database. |
| `GET /ready` | Readiness: `200 {"status":"ready","node_id":"...","version":N}` (plus `"flex":"available"` or `"unavailable"` when a flex database is configured) when PostgreSQL answers and this node's schema is at the database's version (a node that is behind catches up before it answers); otherwise `503`, within 2 seconds. A flex outage does not make a node unready. Open. See [resilience.md](resilience.md). |

## Admin UI (build time)

The admin is built with Vite; these variables are read when you run `pnpm dev` or
`pnpm build` and are baked into the static files. See [admin/README.md](../admin/README.md).

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `VITE_OCHNA_URL` | `http://localhost:8080` | Base URL of the API the admin talks to. |
| `VITE_OCHNA_MOCK` | unset | `1` replaces the API with an in-memory mock (`pnpm dev:mock`, `pnpm build:mock`). |
| `OCHNA_BUILD_DIR` | `build` | Output directory of `pnpm build`. |

## JavaScript SDK and CLI

| Variable | Meaning |
| -------- | ------- |
| `OCHNA_URL` | Server URL used by `ochna codegen` when `--url` is not given. |
| `OCHNA_TOKEN` | API token used by `ochna codegen` (preferred over `--token`, command lines are visible to other users). |

## Development and test tooling

These are not read by the server.

| Variable | Default | Used by | Meaning |
| -------- | ------- | ------- | ------- |
| `TEST_DATABASE_URL` | `postgres://postgres@127.0.0.1:5433/ochna_test` (what `crates/scripts/test-pg.sh` creates); the `just` recipes and CI set `postgres://ochna:ochna@127.0.0.1:5432/ochna` | `cargo test`, `cargo nextest`, `cargo run --release -p ochna-flex --example flex_bench` | PostgreSQL the integration tests run against. They create throw-away schemas and databases in it, so use a disposable server and a **superuser**. |
| `OCHNA_PG_PORT`, `OCHNA_PG_USER`, `OCHNA_PG_DB` | `5432`, `ochna`, `ochna` | `infra/dev-postgres.sh`, compose | Port, superuser and database of the local cluster. |
| `OCHNA_PG_BASE`, `OCHNA_PG_SOCKET_DIR`, `PG_BIN` | `.dev/postgres` (`/var/tmp/ochna-dev-postgres` as root), `/tmp`, auto-detected | `infra/dev-postgres.sh` | Data directory, socket directory and PostgreSQL 16 `bin` directory. |
| `OCHNA_PG_PASSWORD` | `ochna` | `infra/docker-compose.yml` | Password of the compose database. |
| `OCHNA_HTTP_PORT`, `OCHNA_NATS_PORT`, `OCHNA_NATS_MONITOR_PORT`, `OCHNA_VALKEY_PORT` | `8080`, `4222`, `8222`, `6379` | `infra/docker-compose.yml` | Host ports (always bound to `127.0.0.1`). |
| `OCHNA_JWT_SECRET`, `OCHNA_DEV_INSECURE`, `OCHNA_ADMIN_EMAIL`, `OCHNA_ADMIN_PASSWORD`, `OCHNA_CORS_ORIGINS` | see below | `infra/docker-compose.yml` (`app` profile) | Passed to the server container. The compose file defaults to `OCHNA_DEV_INSECURE=1`, administrator `admin@example.com` / `change-me-please-123`, CORS origin `http://localhost:5173`. |
| `PGBIN`, `PGDATA_DIR`, `PGPORT`, `PGSOCKDIR`, `PGDB` | `/usr/lib/postgresql/16/bin`, `/tmp/ochna-pg`, `5433`, `/tmp`, `ochna_test` | `crates/scripts/test-pg.sh` | Test cluster location. Its user is `postgres`, without a password. |

## Container image

[`infra/Dockerfile`](../infra/Dockerfile) builds the server only (see the comments at its top):

- Runs as the non-root user `ochna` (uid/gid 10001) under `tini`.
- `ENV OCHNA_BIND=0.0.0.0:8080` and `EXPOSE 8080`.
- `HEALTHCHECK` calls `GET /health` on the port of `OCHNA_BIND`.
- No secrets are baked in. Pass `DATABASE_URL`, `OCHNA_JWT_SECRET` and the rest at run time.
- It does not contain the admin UI. The server does not embed or serve it today (see
  [ADR-005](adr/005-svelte-spa-admin.md), which proposes embedding it); build `admin/` with
  `pnpm build` and host the files with any web server, pointing `VITE_OCHNA_URL` (at build
  time) at the API and `OCHNA_CORS_ORIGINS` (at run time) at the admin's origin.

`infra/docker-compose.yml --profile app` runs the image next to PostgreSQL for local
try-outs. The image build itself has not been executed in the environment that wrote these
docs (no Docker daemon): the individual steps were run by hand and the Dockerfile was linted
with hadolint. The `docker` job in `.github/workflows/ci.yml` builds it on every pull request.

## Production checklist

A pre-alpha server is not ready for production, but if you expose one anyway:

1. A real `OCHNA_JWT_SECRET` (32+ random bytes, kept in a secret store), `OCHNA_DEV_INSECURE` unset.
2. A dedicated PostgreSQL user and password, not the development defaults, on a private network.
3. `OCHNA_CORS_ORIGINS` set to the exact origins that need it, never `*`.
4. TLS terminated in front of the server (it speaks plain HTTP), for example by a reverse proxy.
   The server does not read `X-Forwarded-For`: behind a proxy every request appears to come from
   the proxy's address, so the login throttle (keyed by email and client address) effectively becomes per email, and the
   client address in session records is the proxy's.
5. Remove `OCHNA_ADMIN_PASSWORD` from the environment after the first start.
6. Back up the PostgreSQL database; it is the only state.
