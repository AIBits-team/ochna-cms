# Ochna HTTP API, Phase 1 (auth, items, administration)

This is the contract between `ochna-server` and its clients (admin UI, `@ochna/client`).
It extends [`api-phase0.md`](api-phase0.md): the schema endpoints keep the shapes documented there
(they are **not** wrapped in the `{data}` envelope) but now require authentication.
Implemented in `crates/ochna-server/src/` (`routes/`, `enforce.rs`, `openapi.rs`); behaviour is covered by
`crates/ochna-server/tests/`.

## Conventions

- JSON over HTTP. Request bodies must be `Content-Type: application/json`.
- **Envelope.** Success: `{"data": ..., "meta"?: {...}}`. Error: HTTP status plus
  `{"error": {"code": "...", "message": "...", "details"?: {...}}}`.
  Exceptions that are not wrapped: `/health`, `/ready`, `/openapi.json` and the Phase 0 `/schema...` endpoints.
- Every `204` response has an empty body.
- Ids are UUID strings. Timestamps are RFC 3339 UTC. Decimals travel as strings.
- Maximum request body: 2 MiB (`OCHNA_BODY_LIMIT_BYTES`); larger bodies get `413 payload_too_large`.
- Unknown keys in request bodies are rejected with `422 validation_error`, except in item data (checked against the
  collection: unknown field is `422 unknown_field`). Unknown query parameters on `GET /items/{c}` are `400 invalid_request`, and so is an unknown `meta` value.
- Unknown routes are `404 not_found` and a wrong method `405 method_not_allowed`, both in the error envelope.

## Authentication

| Request | Principal |
|---------|-----------|
| no `Authorization` header | anonymous: the **Public** role's permissions apply |
| `Authorization: Bearer <JWT>` | the user the access token was issued for |
| `Authorization: Bearer ochna_pat_...` | the user owning the API token, with their *current* role |
| `Authorization: Bearer ochna_agt_...` | an agent acting for its owner, with the owner's *current* role intersected with the agent's cap role ([ADR-010](adr/010-agent-principals.md)); `GET /users/me` adds an `agent` object |

A header that is present but not a valid bearer credential is **never** downgraded to anonymous: it is `401`
(`token_invalid`, or `token_expired` for an expired JWT / API token). Clients refresh on `token_expired`.
Access tokens are JWTs valid for 15 minutes (configurable in `ochna-auth`) and verified statelessly: a role change or
suspension reaches an already issued JWT at its expiry (API tokens are checked against the database on every request).

### `POST /auth/login`

Body `{"email": "...", "password": "..."}` -> `200 {"data": {"access_token", "refresh_token", "expires_in"}}`
(`expires_in` in seconds). `401 invalid_credentials` (unknown user, wrong password, suspended user: indistinguishable),
`429 too_many_attempts` (with `Retry-After`; throttled per email and client address).

### `POST /auth/refresh`

Body `{"refresh_token": "ochna_rt_..."}` -> `200`, same shape as login. The refresh token is single use: it is replaced by a
new one in the same response. Presenting an already used token revokes the whole session and returns `401 token_invalid`.
`401 token_expired` when the refresh token itself expired.

### `POST /auth/logout`

Body `{"refresh_token": "..."}` -> `204`. Revokes the session (idempotent; unknown tokens are accepted silently).

### `GET /users/me`

Requires authentication (`401 unauthenticated` otherwise).

```json
{ "data": { "id": "uuid", "email": "a@example.com", "first_name": "Ada", "last_name": null,
            "role": { "id": "uuid", "name": "Editor" }, "admin": false, "app_access": true } }
```

`role` is `null` for a user without a role (such a user gets the Public permissions); `admin` and `app_access` are
then `false`.

## Items

`{collection}` is the collection name (not the table name). Every item operation resolves the caller's permission for
`(collection, action)` through the policy engine and hands the resulting scope to `ochna-query` (ADR-003).

Permission outcome of any item request:

| situation | response |
|-----------|----------|
| the role has no permission for the action | `403 forbidden`; for an anonymous caller `401 unauthenticated` |
| admin role | unrestricted (also for collections without permission rows) |
| unknown collection (and the caller may act on it) | `404 unknown_collection` |

A permission row restricts: `fields` (allow-list; read, and for create/update also write), `filter` (rows the caller may
see/update/delete; for create/update also the rows the caller may *produce*), `validation` (see below) and `presets`
(values forced on create and update, overriding client input). `$CURRENT_USER`, `$CURRENT_ROLE` and `$NOW` in `filter`,
`validation` and `presets` come from the caller.

Rows outside the caller's `filter` behave as if they did not exist: read/get/update/delete never reveal them
(`404` for single-item routes, nothing matched for bulk routes).

`bigint` and `integer` values in item data must be JSON numbers (a numeric string is `400 invalid_value`; `decimal` is the
type that travels as a string). JavaScript clients cannot represent a bigint beyond 2^53 with `JSON.parse`; the admin
writes such values with `JSON.rawJSON`.

Item data may **not** contain `id`, `created_at` or `updated_at`: `400 invalid_value` with `details: {"field": "id"}`.

### Read permissions on write responses

Created and updated items are returned with the fields the caller may **read**. A role that may create but not read
gets only the system columns (`id`, `created_at`, `updated_at`) back.

### `GET /items/{collection}`

Query parameters (all optional):

| parameter | meaning |
|-----------|---------|
| `fields` | comma separated field names (`id`, `created_at`, `updated_at` allowed); `*` = all readable |
| `filter` | the JSON filter language of `ochna-query` (URL encoded JSON) |
| `sort` | comma separated, leading `-` = descending: `-created_at,title` (rows are tie-broken by `id`) |
| `limit` | 0..1000, default 100 (`400 limit_exceeded` above) |
| `offset` | default 0 |
| `meta` | `total_count` (or `*`; anything else is `400 invalid_request`) adds `meta.total_count`: rows matching filter and permission, ignoring limit/offset |
| `expand` | comma separated relation names (the convention of [graphql.md](graphql.md#relations): `author`, `article_by_author_id`) whose items are embedded in each row: an object or `null` for many-to-one, an array for one-to-many. One level; one batched read per relation, with the caller's permissions on the related collection (`403` if the relation is not readable; `400 invalid_request` for an unknown name). Works across typed and flex collections ([flex.md](flex.md#relations)). |

`200 {"data": [item, ...], "meta"?: {"total_count": 42}}`. Requesting (or filtering/sorting on) a field the role may not
read is `403 field_not_allowed`.

### `POST /items/{collection}`

Body: one object or an array of objects (1 to 1000, all or nothing). `201 {"data": item}` for an object body,
`201 {"data": [item, ...]}` for an array body. Missing required field `422 missing_field`; unique violation
`409 conflict`; a field outside the role's write allow-list `403 field_not_allowed`.

### `GET /items/{collection}/{id}`

`200 {"data": item}`. `404 not_found` if the item does not exist **or** is not visible to the caller. `fields` and
`expand` are the query parameters.

### `PATCH /items/{collection}/{id}`

Body: a partial object (at least one field). `200 {"data": item}`; `404 not_found` if missing or not visible/updatable.

### `DELETE /items/{collection}/{id}`

`204`; `404 not_found` if missing or not visible/deletable.

### `PATCH /items/{collection}` (bulk)

Body `{"keys": ["<uuid>", ...]}` **or** `{"filter": {...}}` (exactly one), plus `"data": {...}` (the patch).
`200 {"data": [updated items]}`. `keys` holds at most 1000 ids; an empty `keys` list is a no-op (`{"data": []}`) but the caller still needs the permission for the action.
An empty filter `{}` is `400 invalid_operation` (a missing filter can never mean "every row"); so is any filter that
trivially matches every row, such as `{"_and": []}` or `{"_or": [{}]}` (an `_or` with an empty branch, which is what
`{"_or": [{"title": undefined}]}` becomes after JSON encoding). Rows that are missing or
invisible are skipped silently.

### `DELETE /items/{collection}` (bulk)

Body `{"keys": [...]}` or `{"filter": {...}}`. `204` whatever number of rows matched. Same rules as above.

### Content workflow routes

Collections created with (or later given) `"workflow": "draft_publish"` have a status, hide drafts from read-only callers
and add `POST /items/{c}/{id}/publish`, `POST /items/{c}/{id}/unpublish`, `PUT|DELETE /items/{c}/{id}/schedule` and the
bulk `POST /items/{c}/publish|unpublish`, guarded by the `publish` permission. See [content-workflow.md](content-workflow.md).

### Write checks inside one transaction

Every create/update runs in **one transaction** together with its checks; a failed check rolls the whole operation back
(no partial effects, also for bulk updates):

1. **Scope check.** After the write, every written row must satisfy the permission's `filter`. A row that would fall
   outside it (for example creating an item with `owner` of somebody else without a preset forcing `owner`, or an update
   that moves a row out of the caller's scope) gives `403 forbidden`.
2. **Validation.** If the permission has a `validation` expression (the same JSON filter language), every written row
   must satisfy it, otherwise `400 validation_failed` (`message` explains, `details.rows` is the number of offending
   rows). Example: `{"status": {"_in": ["draft", "review"]}}` lets a role only ever produce draft or review items.

## Administration (admin role only)

All endpoints below need an administrator (`401 unauthenticated`, `403 forbidden` for everyone else) and use the `{data}`
envelope.

### Roles

| | |
|-|-|
| `GET /roles` | `{data: [role]}`, sorted by name; the Public pseudo role is not listed |
| `POST /roles` | body `{name, description?, admin_access?, app_access?}` -> `201 {data: role}`; `409 role_exists` |
| `GET /roles/{id}` | `{data: role}`; `id` may be the literal `public` (returns the pseudo role with `id: "public"`) |
| `PATCH /roles/{id}` | any of `name, description, admin_access, app_access` (at least one) -> `{data: role}`; not for `public` (`400 invalid_operation`) |
| `DELETE /roles/{id}` | `204` (not for `public`: `400 invalid_operation`); `409 role_in_use` while users have it or for the built-in Administrator role |

```json
{ "id": "uuid", "name": "Editor", "description": "", "admin_access": false, "app_access": true,
  "is_system": false, "created_at": "...", "updated_at": "..." }
```

### Permissions

| | |
|-|-|
| `GET /roles/{id}/permissions` | `{data: [permission]}` (`id` may be `public`) |
| `PUT /roles/{id}/permissions` | body: an array of permissions, **replaces the whole list** -> `{data: [permission]}` |

```json
{ "collection": "article", "action": "read",
  "fields": ["title", "views"] , "filter": {"owner": {"_eq": "$CURRENT_USER"}},
  "validation": null, "presets": {"owner": "$CURRENT_USER"} }
```

`action` is `create|read|update|delete|publish` (`publish` only matters for collections with a [content workflow](content-workflow.md)); `fields: null` = all fields (`[]` = none); `filter`, `validation`, `presets`
are `null` or objects (`filter` and `validation` must parse as filters, `presets` is an object of field -> value).
`id` and `role_id` are accepted and ignored in the input, so a GET result can be PUT back. Duplicate
`(collection, action)`: `409 duplicate_permission`. Changes apply on this node immediately and on every other node
within milliseconds (PostgreSQL `NOTIFY`).

### Users

| | |
|-|-|
| `GET /users?limit&offset` | `{data: [user]}` (limit 1..1000, default 100), sorted by email |
| `POST /users` | `{email, password?, first_name?, last_name?, role_id?}` -> `201 {data: user}`; without `password` the user is `invited` and cannot log in; `409 user_exists`; `422 weak_password` |
| `GET /users/{id}` | `{data: user}` |
| `PATCH /users/{id}` | any of `email, first_name, last_name, role_id` (null clears), `status` (`active|suspended`), `password` -> `{data: user}`; suspending or setting a password ends all sessions of the user |
| `DELETE /users/{id}` | `204`; deleting your own account is `400 invalid_operation` |

```json
{ "id": "uuid", "email": "a@example.com", "first_name": null, "last_name": null, "status": "active",
  "role_id": "uuid|null", "created_at": "...", "updated_at": "...", "last_login_at": "...|null" }
```

The password hash is never returned.

### API tokens

| | |
|-|-|
| `GET /tokens?user_id=` | `{data: [token]}` of that user (default: the caller); newest first |
| `POST /tokens` | `{name, user_id?, expires_at?}` (`user_id` default: the caller; `expires_at` RFC 3339, future) -> `201 {data: {...token, "token": "ochna_pat_..."}}`. **The secret is returned only here.** |
| `DELETE /tokens/{id}` | `204`; revokes the token (idempotent) |

```json
{ "id": "uuid", "user_id": "uuid", "name": "ci", "prefix": "ab12cd34", "created_at": "...",
  "expires_at": null, "last_used_at": null, "revoked_at": null }
```

## Activity log and revisions (ADR-009)

Every item create, update and delete (REST, GraphQL and SOAP alike) and every applied schema change is recorded in the
append-only activity log, in the same transaction as the change (a refused or rolled-back write leaves no entry).
Each item write and schema change also stores a revision: the full item after the write (`null` after a delete) and
the delta of changed fields, versioned per item from 1. Schema changes are revisions of the collection `$schema`,
keyed by collection name.

### `GET /activity` (admin only)

Newest first, `{data: [activity], meta?}`. An activity: `id`, `at`, `actor` (`{kind, id, on_behalf_of}`; `kind` is
`user`, `agent`, `token`, `anonymous` or `system`), `action` (`item.create`, `item.update`, `item.delete`, `item.publish`, `item.unpublish`, `item.schedule` (content workflow, see [content-workflow.md](content-workflow.md)),
`schema.apply`), `collection`, `item`, `change_set_id`, `ip`, `summary` (`fields` changed, `bulk: n` for bulk writes,
or the schema `change`, `class`, `operations`, `schema_version`), `revision_id`.

Query: `collection`, `item`, `actor` (uuid), `actor_kind`, `action` (exact, or a prefix such as `item.*`),
`change_set` (uuid), `since` / `until` (RFC 3339; `at >= since`, `at < until`), `limit` (default 100, max 1000),
`offset`, `meta=total_count`. Unknown parameters are `400`.

### `GET /items/{collection}/{id}/revisions`

The item's revisions, newest first (`id`, `activity_id`, `collection`, `item`, `version`, `data`, `delta`, `at`,
`action`, `actor`); paging as above. Administrators see every revision in full, also of deleted items. Anyone else
needs read permission on the item as it is now (`404` when it does not exist or is not visible) and sees only the
fields that permission lets them read.

### `GET /revisions/{id}` (admin only)

One revision in full; `404` when unknown.
### Agents

Agents ([ADR-010](adr/010-agent-principals.md)) act on behalf of an owner. Their effective permissions are the owner's role
intersected with the optional cap role (actions both allow, fields intersected, filters and validations combined with `_and`).
An agent is an administrator only when both roles are admin roles, and agent callers are always refused (`403`) on `/agents`,
`/roles`, `/users` and `/tokens`. A paused agent's token gets `403`; a revoked token or an inactive owner `401 token_invalid`;
an expired token `401 token_expired`. All checks run on every request.

| | |
|-|-|
| `GET /agents` | `{data: [agent]}` |
| `POST /agents` | `{name, description?, owner_user_id?, autonomy_level?, cap_role_id?, max_runs_per_day?, max_tokens_per_day?}` (`owner_user_id` default: the caller; `autonomy_level` `suggest`, `draft` (default), `edit` or `publish`) -> `201 {data: agent}` |
| `GET /agents/{id}` | `{data: agent}` |
| `PATCH /agents/{id}` | any of the create fields plus `status`; `null` clears `cap_role_id` and the budgets |
| `DELETE /agents/{id}` | `204`; deletes the agent and its tokens |
| `POST /agents/{id}/pause`, `POST /agents/{id}/resume` | `{data: agent}` |
| `GET /agents/{id}/tokens` | `{data: [token]}`, newest first |
| `POST /agents/{id}/tokens` | `{name, expires_at?}` (default expiry: now + `OCHNA_AGENT_TOKEN_TTL_SECS`, 24 hours) -> `201 {data: {...token, "token": "ochna_agt_..."}}`. **The secret is returned only here.** |
| `DELETE /agents/{id}/tokens/{tid}` | `204`; revokes the token (idempotent), effective on the next request |

Budgets are stored only; they are not enforced yet. A role used as a cap cannot be deleted (`409 role_in_use`).

## Schema endpoints (Phase 0 shapes)

Unchanged, see `api-phase0.md`, with these access rules:

| endpoint | who |
|----------|-----|
| `GET /schema` | any authenticated principal whose role has `app_access` (or `admin_access`); `401 unauthenticated` for anonymous, `403 forbidden` otherwise |
| `POST /schema/...`, `PATCH /schema/...`, `DELETE /schema/...` | admin only |
| `GET /health`, `GET /ready` | open |

Errors on these endpoints use the same `{error: {code, message}}` shape (as in Phase 0).

## OpenAPI

`GET /openapi.json` returns an OpenAPI **3.1** document generated at runtime from the current schema snapshot (same
access rule as `GET /schema`). It contains the item routes of every collection (`list`, `create`, `get`, `update`,
`delete`, bulk update/delete) with component schemas `<name>` / `<name>Create` / `<name>Update` per collection (`<name>` is the collection name as is, for example `article` and `articleCreate`; collection names are lower case, so these never collide with each other or with `Error`, `TokenPair`, `Me`), the
auth endpoints, `GET /users/me`, and the shared `Error` schema. It is cached per schema version and rebuilt lazily when
the version changes. Collection routes are literal paths (`/items/article`), so one document describes exactly what
exists. Field type mapping: `string`,`text` -> string; `integer` -> integer (int32); `bigint` -> integer (int64);
`boolean` -> boolean; `decimal` -> string (`format: decimal`); `timestamp` -> string (`date-time`); `uuid` -> string
(`uuid`); `json` -> any value. Nullable fields are `type: [T, "null"]`. The workflow routes (`publish`, `unpublish`, `schedule`, bulk) appear only for collections with a content workflow, whose managed fields (`status`, ...) are read-only in the schemas. Administration endpoints are not included.

## Errors

| status | `error.code` | when |
|--------|--------------|------|
| 400 | `invalid_request` | body is not JSON, wrong content type, bad query string, unknown `meta` value |
| 400 | `invalid_filter`, `invalid_operator`, `too_many_conditions`, `filter_too_deep` | filter problems (query crate) |
| 400 | `invalid_value` | value cannot be converted to the field type, NOT NULL violation, or client-set `id`/`created_at`/`updated_at` (`details.field`) |
| 400 | `limit_exceeded`, `invalid_operation` | limit/batch too large; empty patch, empty filter target, empty items |
| 400 | `validation_failed` | the permission's `validation` rejected the written data |
| 401 | `unauthenticated` | anonymous caller without permission, or endpoint needing a login |
| 401 | `token_expired` | access token, API token or refresh token past expiry (clients refresh and retry) |
| 401 | `token_invalid`, `invalid_credentials` | bad, revoked or reused token; wrong login |
| 403 | `forbidden` | authenticated but not allowed (no permission, not admin, write outside the permission's row scope) |
| 403 | `field_not_allowed` | field outside the role's allow-list |
| 403 | `unresolved_variable` | `$CURRENT_ROLE` used by a permission of a user without role |
| 404 | `not_found`, `unknown_collection` | missing or invisible item/role/user/token; unknown route; unknown collection or schema entity |
| 405 | `method_not_allowed` | the route exists but not for this method |
| 409 | `conflict`, `user_exists`, `role_exists`, `role_in_use`, `duplicate_permission` | uniqueness / state conflicts |
| 409 | `confirmation_required`, `migration_failed` | schema changes (Phase 0) |
| 413 | `payload_too_large` | body over the limit |
| 422 | `unknown_field`, `missing_field`, `validation_error`, `weak_password`, `invalid_input` | semantically invalid input |
| 429 | `too_many_attempts` | login throttle; `Retry-After` header, `details.retry_after` seconds |
| 501 | `not_supported` | reserved features (relations) |
| 503 | `schema_busy` | schema change in progress (Phase 0) |
| 503 | `database_unavailable` | the database cannot be reached or refused the connection right now (restart, pool exhausted for longer than `OCHNA_DB_ACQUIRE_TIMEOUT_MS`); `Retry-After: 1`, safe to retry (a write's outcome is unknown only if the connection broke after the commit was sent) |
| 503 | `flex_unavailable` | the collection is a flex collection and the flex database is not reachable (or not configured on this node) |
| 504 | `request_timeout` | the request took longer than `OCHNA_REQUEST_TIMEOUT_SECS`; for a write the outcome is unknown |
| 500 | `internal_error` | anything unexpected. The message is always `internal error`; details are only in the server log |

## Configuration (environment)

| variable | default | meaning |
|----------|---------|---------|
| `DATABASE_URL`, `OCHNA_BIND`, `OCHNA_NODE_ID`, ... | | as in Phase 0 |
| `OCHNA_JWT_SECRET` | **required** | HS256 secret, at least 32 bytes. The server refuses to start without it |
| `OCHNA_DEV_INSECURE` | unset | `1`: a missing secret is replaced by a random one (sessions die on restart; a warning is logged) and CORS is permissive unless `OCHNA_CORS_ORIGINS` is set. Never use in production |
| `OCHNA_ADMIN_EMAIL`, `OCHNA_ADMIN_PASSWORD` | unset | if both are set, the first administrator is created on startup when the database has no users yet (idempotent) |
| `OCHNA_CORS_ORIGINS` | none (permissive in dev mode) | comma separated list of allowed origins, or `*` |
| `OCHNA_BODY_LIMIT_BYTES` | `2097152` | maximum request body size |
| `OCHNA_ACCESS_TOKEN_TTL_SECS` and the other `OCHNA_*` auth variables | | see `crates/ochna-auth/src/config.rs` |

## Example session

```sh
curl -s localhost:8080/auth/login -H 'content-type: application/json' \
  -d '{"email":"admin@example.com","password":"..."}'                       # {"data":{"access_token":...}}
T=...access token...
curl -s -X POST localhost:8080/schema/collections -H "authorization: Bearer $T" -H 'content-type: application/json' \
  -d '{"name":"article","fields":[{"name":"title","type":"string","nullable":false}]}'
curl -s -X POST localhost:8080/items/article -H "authorization: Bearer $T" -H 'content-type: application/json' \
  -d '{"title":"Hello"}'                                                    # 201 {"data":{"id":...,"title":"Hello",...}}
curl -s 'localhost:8080/items/article?sort=-created_at&meta=total_count' -H "authorization: Bearer $T"
```
