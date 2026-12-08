# Ochna HTTP API, Phase 0 (schema management)

This is the contract between `ochna-server` and the admin UI. Everything is JSON over HTTP.
Implemented in `crates/ochna-server/src/api.rs`; behaviour is covered by the integration tests in
`crates/ochna-server/tests/`.

- Default listen address: `127.0.0.1:8080` (`OCHNA_BIND`). In a container use `0.0.0.0:8080`.
- CORS was fully permissive in Phase 0; Phase 1 makes it configurable (see `api-phase1.md`).
- Request bodies must be `Content-Type: application/json`. Unknown keys in bodies are rejected (422).
- Phase 0 had no authentication. Since Phase 1 every endpoint here requires auth: see [`api-phase1.md`](api-phase1.md).

## Concepts

**Collection**: a user-defined data model. `name` matches `[a-z][a-z0-9_]*`, at most 61 characters, and must
not start with `ochna_`. Each collection is stored in a real PostgreSQL table named `c_<name>`.
Every table also has system columns `id` (uuid, primary key), `created_at` and `updated_at`
(timestamptz). They are not listed in `fields`, and field names `id`, `created_at`, `updated_at` are reserved.

**Field**: `[a-z][a-z0-9_]{0,62}`, not an SQL reserved word (for example `select`, `table`, `order`, `user`, `group`
are rejected for fields; they are fine as collection names).

| `type`      | PostgreSQL column | `default` accepts                                  |
|-------------|-------------------|----------------------------------------------------|
| `string`    | `varchar(255)`    | string up to 255 characters                        |
| `text`      | `text`            | string                                             |
| `integer`   | `integer`         | integer in the 32-bit range                        |
| `bigint`    | `bigint`          | integer                                            |
| `boolean`   | `boolean`         | `true` / `false`                                   |
| `decimal`   | `numeric`         | number, or a decimal string such as `"9.90"`       |
| `timestamp` | `timestamptz`     | RFC 3339 string, for example `"2026-01-01T00:00:00Z"` |
| `uuid`      | `uuid`            | UUID string                                        |
| `json`      | `jsonb`           | any JSON value (not `null`)                        |

Defaults are constants only (no `now()` or generated values yet). A default of `null` means "no default".

### Field object

```json
{ "id": "uuid (read-only)", "name": "title", "type": "string", "nullable": true, "unique": false, "default": null }
```

- In requests `nullable` defaults to `true`, `unique` to `false`, `default` to none.
- `id` is a stable identity that survives renames. The server assigns it. Clients may omit it.

### Collection object

```json
{ "id": "uuid", "name": "article", "mode": "typed", "fields": [ /* field objects, in definition order */ ] }
```

`mode` is `typed` (a PostgreSQL table, the default) or `flex` (schema-flexible EAV storage in the flex database; see
[flex.md](flex.md)). A flex collection also has `infer_attributes` (bool) and `max_attributes` (int). The mode is chosen
when the collection is created. The only change allowed afterwards is **promotion**, `PATCH /schema/collections/{name}` with
`{"mode": "typed"}` on a flex collection (plan class `rewrite`, needs `?confirm=true`, see [flex.md](flex.md#promotion-a-flex-collection-becomes-typed));
typed to flex is `422 validation_error`.

## Schema versions and nodes

The schema has one global, monotonically increasing integer `version` (0 on an empty database; +1 for every applied
change). Every response that mentions a version also carries the `node_id` of the node that answered. After a change
commits, the node that applied it serves the new schema immediately; other nodes pick it up through
PostgreSQL `NOTIFY` (about 100 ms debounce) with a 5 s poll as fallback. Two nodes can therefore briefly report
different versions. Poll `GET /schema` and compare `version` to follow convergence.

## Change classification and confirmation

Every schema change is turned into operations, each classified by the migration planner:

| class         | meaning                                                                 | examples |
|---------------|-------------------------------------------------------------------------|----------|
| `instant`     | metadata-only, runs without confirmation                               | create table, add nullable column, add column with constant default, rename column, drop NOT NULL, change default, drop index |
| `rewrite`     | may rewrite or scan the table, take long locks, or fail on existing data | change type, set NOT NULL, add unique index on an existing column, add NOT NULL column without default |
| `destructive` | loses data                                                              | drop column, drop collection |

The class of a change is the most dangerous class among its operations. `rewrite` and `destructive` changes are only
executed when the request contains `"confirm": true` (in the JSON body, or `?confirm=true` in the query string).
Without it nothing is executed and the server answers **409** with `error.code = "confirmation_required"` and the full
plan including the SQL, so the UI can show it and ask the user.

`?dry_run=true` on any mutating endpoint returns the plan (200) and never executes anything, even with `confirm`.

A classification of `rewrite` is conservative: the server does not inspect row counts. A confirmed change that then
fails on existing data (for example changing `string` to `integer` when a row contains `"abc"`) is rolled back
completely and returns 409 `migration_failed`.

## Endpoints

### `GET /health`

Liveness. `200 {"status":"ok"}`. Does not touch the database.

### `GET /ready`

Readiness. `200 {"status":"ready","node_id":"node-a","version":5}` when the database answers and this node's schema
is at the database's version (a node that is behind reloads before it answers; with a flex database configured the body
also has `"flex":"available"|"unavailable"`, which does not change the status code). `503
{"status":"unavailable","node_id":"node-a"}` otherwise, within 2 seconds. See [resilience.md](resilience.md).

### `GET /schema`

The current schema snapshot of this node. Collections are sorted by name.

```json
{
  "version": 3,
  "node_id": "node-a",
  "collections": [
    {
      "id": "8e14e003-f64a-434e-a9e5-a653593ab38a",
      "name": "article",
      "fields": [
        { "id": "0244fe06-...", "name": "title", "type": "string", "nullable": false, "unique": false, "default": null },
        { "id": "42afba26-...", "name": "slug",  "type": "string", "nullable": true,  "unique": true,  "default": null },
        { "id": "6b739c15-...", "name": "views", "type": "integer", "nullable": false, "unique": false, "default": 0 }
      ]
    }
  ]
}
```

### `POST /schema/collections`

Create a collection and its table.

Query: `dry_run` (bool), `confirm` (bool). Body:

```json
{
  "name": "article",
  "fields": [
    { "name": "title", "type": "string", "nullable": false },
    { "name": "slug", "type": "string", "unique": true },
    { "name": "views", "type": "integer", "nullable": false, "default": 0 }
  ],
  "confirm": false
}
```

`fields` may be empty or omitted. Responses: `201` applied, `200` dry run, `409` name exists (`conflict`), `409`
`migration_failed` (rolled back), `422` validation error.

Optional keys for a **flex** collection (see [flex.md](flex.md)): `"mode": "flex"` (default `"typed"`),
`"infer_attributes": false` (default) and `"max_attributes": 256` (1 to 1000). They are `422 validation_error` on a typed
collection. Without a configured flex database (`OCHNA_FLEX_DATABASE_URL`) creating a flex collection is
`422 flex_not_configured`. A flex collection has no table: its plan has no SQL.

Optional **annotations** (Phase 2.5, [ADR-011](adr/011-mcp-server.md)) on the collection and on each field:
`"description"` (what it holds, at most 2000 characters) and `"agent_hint"` (guidance for AI agents, at most 2000
characters). Plain text; surrounding whitespace is trimmed and an empty string means "none". They are returned by
`GET /schema` only when set, appear in OpenAPI (`description`, `x-agent-hint`) and in the MCP `describe_*` tools, and never
reach DDL.

### `PATCH /schema/collections/{name}`

Change collection metadata. All keys are optional, but at least one is required (`confirm` as everywhere):

- `description`, `agent_hint` (any collection): a string sets the annotation, `null` or `""` clears it.
- `infer_attributes` (bool), `max_attributes` (int): the settings of a **flex** collection; `422` on a typed collection.
  Lowering `max_attributes` below the number of attributes the collection has is `409 conflict`.

Registry-only: always `instant`, no SQL (an annotation change is the operation `set_annotations`, a flex settings change
`set_flex_options`); the schema version still advances so every node picks it up.

### `POST /schema/collections/{name}/fields`

Add a field. The body is a field object plus the optional `confirm` flag:

```json
{ "name": "body", "type": "text", "nullable": true, "unique": false, "default": null, "confirm": false }
```

`201` applied. `404` unknown collection. `409` field exists. A NOT NULL field without a default is `rewrite`
(it cannot be added to a table that already has rows, and is refused with `migration_failed` if it has any).

### `PATCH /schema/collections/{name}/fields/{field}`

Change a field. All keys are optional; omitted keys are left unchanged. `description` and `agent_hint` set (string) or
clear (`null`, `""`) the field's annotations; a change of annotations alone is `instant` with no SQL, and annotations
never change the class of a change that has other parts.

```json
{ "name": "headline", "type": "bigint", "nullable": false, "unique": true, "default": 5, "confirm": true }
```

- `name`: rename (instant, data is preserved, a unique index follows the column).
- `type`: type change (`rewrite`). Supported conversions: any type to `text`/`string`; `string`/`text` to any
  type (fails at execution time if data does not parse); numeric types among themselves; boolean to and from numeric
  types; anything to `json` (wrapped as a JSON value); `json` back to scalar types. Others (for example `uuid` to
  `timestamp`) are rejected with 422. If `type` changes and `default` is not sent, the old default is kept only if it
  is still valid for the new type, otherwise it is dropped.
- `nullable`: `false` is `rewrite` (scans for NULLs, fails if any exist); `true` is instant.
- `unique`: `true` is `rewrite` (builds a unique index, fails on duplicates); `false` is instant.
- `default`: a value sets it, an explicit `null` clears it (instant). Absent leaves it alone.

An empty change (nothing differs) returns `200` with `"applied": false`, empty `operations`, and an unchanged version.
Renaming a field to a name that another field already has returns 422 (duplicate field name).

### `DELETE /schema/collections/{name}/fields/{field}`

Drop a column. `destructive`: needs `?confirm=true`. Query flags only, no body.

### `DELETE /schema/collections/{name}`

Drop the collection and its table, with all data. `destructive`: needs `?confirm=true`.

## Change response

Returned by every mutating endpoint (including the 409 `confirmation_required` case):

```json
{
  "node_id": "node-a",
  "applied": true,
  "dry_run": false,
  "confirmation_required": false,
  "version": 3,
  "class": "instant",
  "operations": [
    {
      "kind": "rename_column",
      "class": "instant",
      "description": "rename column c_article.body to content",
      "sql": ["ALTER TABLE \"c_article\" RENAME COLUMN \"body\" TO \"content\""]
    }
  ],
  "collection": { "id": "...", "name": "article", "fields": [ ... ] }
}
```

| key                     | meaning |
|-------------------------|---------|
| `applied`               | the change was executed and committed |
| `dry_run`               | the request was a dry run |
| `confirmation_required` | nothing was executed because the plan is `rewrite`/`destructive` and `confirm` was not set |
| `version`               | schema version after the change; the current version if nothing was applied |
| `class`                 | `instant`, `rewrite` or `destructive` (the most dangerous operation in the plan) |
| `operations[].kind`     | `create_table`, `add_column`, `rename_column`, `alter_column_type`, `set_not_null`, `drop_not_null`, `set_default`, `add_index`, `drop_index`, `drop_column`, `drop_table` |
| `operations[].sql`      | the exact statements, in execution order |
| `collection`            | the resulting definition of the affected collection; `null` after dropping a collection. In a dry run, `id`s of new objects are provisional |

When `confirmation_required` is true the response status is **409** and the body additionally contains
`"error": {"code": "confirmation_required", "message": "..."}`.

Status codes: `201` something was created (collection or field), `200` otherwise, including dry runs and no-ops.

## Errors

All errors other than the 409 `confirmation_required` case have the shape:

```json
{ "error": { "code": "validation_error", "message": "invalid collection name 'Bad': must match [a-z][a-z0-9_]{0,60}" } }
```

| status | `error.code`            | when |
|--------|-------------------------|------|
| 400    | `invalid_request`       | body is not valid JSON, bad query string |
| 404    | `not_found`             | unknown collection or field |
| 409    | `conflict`              | collection or field already exists |
| 409    | `confirmation_required` | rewrite/destructive change without `confirm` (full change response, see above) |
| 409    | `migration_failed`      | a statement failed (for example bad data for a type change); includes `error.sql` with the failing statement. The whole change was rolled back: DDL, registry rows, version and journal |
| 422    | `validation_error`      | invalid name, unknown type, default does not fit the type, unsupported type conversion, unknown body key |
| 503    | `schema_busy`           | another schema change holds the DDL lock, or a table lock was not obtained within 2 s. Sent with `Retry-After: 1`; safe to retry |
| 500    | `database_error`, `internal_error` | unexpected; details are only in the server log |

## Guarantees

- One schema change is one PostgreSQL transaction: advisory lock, registry rows, version bump, journal rows and the
  DDL commit or roll back together. A rejected or failed request leaves no trace (the version counter does not move).
- Only one DDL transaction runs at a time across all nodes (advisory lock; `lock_timeout` of 2 s).
- Identifiers are validated against a strict pattern before they reach SQL, and DDL is generated with quoted
  identifiers, so user input cannot inject SQL.
- Every applied operation is journaled with its SQL text and class in `ochna_migrations`; every version has a JSON diff
  in `ochna_schema_versions`.

## Example session

```sh
curl -s localhost:8080/schema
curl -s -X POST localhost:8080/schema/collections -H 'content-type: application/json' \
  -d '{"name":"article","fields":[{"name":"title","type":"string","nullable":false}]}'
curl -s -X POST localhost:8080/schema/collections/article/fields -H 'content-type: application/json' \
  -d '{"name":"body","type":"text"}'
curl -s -X PATCH localhost:8080/schema/collections/article/fields/body -H 'content-type: application/json' \
  -d '{"name":"content"}'
curl -s -X DELETE localhost:8080/schema/collections/article/fields/content            # 409, shows the SQL
curl -s -X DELETE 'localhost:8080/schema/collections/article/fields/content?confirm=true'
```
