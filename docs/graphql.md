# GraphQL API

Ochna serves GraphQL at `POST /graphql`. It is a thin adapter over the same operation IR and the
same enforcement point as REST ([ADR-003](adr/003-operation-ir-and-protocol-adapters.md),
[ADR-006](adr/006-graphql-adapter.md)): permissions, field restrictions, row filters, presets,
validation, post-write checks and limits behave exactly as they do for `/items`, because they are
the same code. The schema is generated from the live schema snapshot, so a collection or field you
add is in GraphQL as soon as the node has loaded the new schema version, without a restart.

Contents: [Quick start](#quick-start), [Authentication](#authentication), [Generated schema](#generated-schema),
[Filtering](#filtering), [Sorting and paging](#sorting-and-paging), [Relations](#relations), [Mutations](#mutations),
[Errors](#errors), [Limits](#limits), [Introspection](#introspection), [Playground](#playground),
[Differences from REST](#differences-from-rest).

## Quick start

```bash
TOKEN=$(curl -s localhost:8080/auth/login -H 'content-type: application/json' \
  -d '{"email":"admin@example.com","password":"..."}' | jq -r .data.access_token)

curl -s localhost:8080/graphql \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"query":"{ article_list(limit: 5, sort: [{field: created_at, direction: DESC}]) { items { id title } total_count } }"}'
```

The body is the usual GraphQL-over-HTTP JSON: `{"query": "...", "variables": {...}, "operationName": "..."}`.
The content type must be `application/json`. Only `POST` is supported (queries included). A successful
execution answers `200 {"data": ..., "errors"?: [...]}`; see [Errors](#errors) for the rest.

With variables:

```bash
curl -s localhost:8080/graphql -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d '{
  "query": "query($f: ArticleFilter, $n: Int) { article_list(filter: $f, limit: $n) { items { id title } } }",
  "variables": {"f": {"status": {"_eq": "published"}}, "n": 10}
}'
```

## Authentication

The same as REST (see [api-phase1.md](api-phase1.md#authentication)); the header is read before the body:

| Request | Principal |
| ------- | --------- |
| no `Authorization` header | anonymous: the Public role's permissions apply |
| `Authorization: Bearer <JWT>` | the user the access token was issued for |
| `Authorization: Bearer ochna_pat_...` | the owner of the API token, with their current role |

A header that is present but invalid is never downgraded to anonymous: the response is `401` with a
GraphQL-shaped body, `{"errors":[{"message": ..., "extensions": {"code": "token_invalid" | "token_expired", "status": 401}}]}`.

## Generated schema

For every collection `article` (names are `PascalCase` of the collection name; a clash gets a `_` suffix):

| Kind | Name |
| ---- | ---- |
| object | `Article`: `id`, `created_at`, `updated_at`, one field per collection field, relation fields |
| page | `ArticlePage`: `items: [Article!]!`, `total_count: Int!` |
| query | `article(id: UUID!): Article` and `article_list(filter, sort, limit, offset): ArticlePage` |
| mutations | `create_article`, `create_article_many`, `update_article`, `update_article_many`, `delete_article`, `delete_article_many` |
| inputs | `ArticleFilter`, `ArticleSort`, `ArticleCreateInput`, `ArticleUpdateInput` |
| enum | `ArticleSortField` (every column) |

Scalars: `UUID`, `DateTime` (RFC 3339), `BigInt`, `Decimal` and `JSON`. `BigInt` and `Decimal` are JSON
strings in responses (a number is accepted in input for `BigInt`), because JavaScript cannot represent a
64-bit integer; `integer` is `Int`. Everything but the system columns is nullable in the schema, because
a role may be allowed to see only some fields and a permission preset may supply required ones.

A collection that has no fields of its own gets no create or update inputs and mutations.

## Filtering

`filter` mirrors the REST filter language ([ochna-query](../crates/ochna-query)) as a typed input. A field
name maps to an operator object; several operators on one field, or several fields, must all match.

```graphql
{
  article_list(filter: {
    _or: [
      { status: { _eq: "published" }, views: { _gte: 100 } },
      { title: { _icontains: "rust" } }
    ],
    _not: { author_id: { _null: true } }
  }) { items { id title } }
}
```

| Operators | Field types |
| --------- | ----------- |
| `_eq`, `_neq`, `_null`, `_nnull` | all |
| `_in`, `_nin` (at most 1000 values) | all except `json` |
| `_lt`, `_lte`, `_gt`, `_gte`, `_between: [from, to]` | string, integer, bigint, decimal, timestamp |
| `_contains`, `_icontains`, `_starts_with`, `_istarts_with`, `_ends_with`, `_empty` | string |
| `_contains` (JSON containment) | json |

`_and: [Filter!]`, `_or: [Filter!]` and `_not: Filter` combine filters. The system columns (`id`,
`created_at`, `updated_at`) can be filtered and sorted on. Filtering or sorting on a field the role may not
read is `field_not_allowed`, as in REST. Limits of the filter language (conditions, depth) apply and are
reported with the REST codes (`too_many_conditions`, `filter_too_deep`, ...).

## Sorting and paging

```graphql
{ article_list(sort: [{field: views, direction: DESC}, {field: title}], limit: 20, offset: 40) {
    items { id title }
    total_count
} }
```

`direction` is `ASC` (default) or `DESC`; rows are tie-broken by `id`. `limit` is 0 to 1000 (default 100;
more is `limit_exceeded`), `offset` defaults to 0, a negative number is `invalid_value`. `total_count` is
the number of rows matching the filter and the caller's permission, ignoring `limit` and `offset`; the
count query only runs when the field is selected.

## Relations

Ochna's schema has no relation concept yet, so the adapter derives relations from a naming convention and exposes them as
fields (REST exposes the same relations as `?expand=`, [api-phase1.md](api-phase1.md)); they work between typed and flex
collections in every combination ([flex.md](flex.md#relations)):

* many-to-one: a `uuid` field called `<collection>_id` where the collection `<collection>` exists gives the
  field `<collection>` (the related item or `null`). `article.author_id` gives `Article.author: Author`.
* one-to-many: the other direction, named `<source>_by_<fk>`: `Author.article_by_author_id: ArticlePage`,
  with the same `filter`, `sort`, `limit` and `offset` arguments as a list.

A real field, a system column or an earlier relation with the same name always wins; the relation is then
skipped. Switch the derivation off with `OCHNA_GRAPHQL_INFER_RELATIONS=false`.

Relations are loaded with one batched query per relation field per request (a per-request dataloader), never one per
parent row: a list of 100 articles with their authors is two reads. Every relation read goes through the
enforcement point with the caller's permission on the related collection, so a relation you may not read is
an error on that field (with its own `code`) and the siblings are unaffected. A batched one-to-many load
reads at most `OCHNA_GRAPHQL_MAX_RELATION_ROWS` rows (default 10000) and fails with `limit_exceeded` beyond it.

## Mutations

```graphql
mutation {
  create_article(data: {title: "Hello", author_id: "3f1c..."}) { id title }
  create_article_many(data: [{title: "A"}, {title: "B"}]) { id }
  update_article(id: "...", data: {title: "New"}) { id title updated_at }
  update_article_many(keys: ["...", "..."], data: {status: "archived"}) { id }
  update_article_many(filter: {status: {_eq: "draft"}}, data: {status: "review"}) { id }
  delete_article(id: "...") { id }
  delete_article_many(keys: ["...", "..."])        # Int: the number of deleted items
}
```

Collections with a [content workflow](content-workflow.md) also have `publish_c(id)`, `unpublish_c(id, archive)`,
`schedule_c(id, publish_at, unpublish_at)` and the bulk `publish_c_many` / `unpublish_c_many` (`keys` or `filter`). They need
the `publish` permission, and reads hide drafts from callers who may not edit them. The managed fields (`status`,
`published_at`, `publish_at`, `unpublish_at`) are readable and filterable but not part of the create/update input types.

Typed workflow collections also have pending draft versions of published items ([ADR-017](adr/017-content-versions.md),
[content-workflow.md](content-workflow.md#content-versions-a-pending-version-of-a-published-item)): `update_c` of a published item
saves a pending version, the `version: DRAFT` argument of `c` and `c_list` reads it (needs `update` or `publish`),
`c_draft(id)` describes it (`version`, `changed_fields`, ...), `discard_draft_c(id, expected_draft_version)` drops it, and
`expected_draft_version: BigInt` on `update_c` and `publish_c` gives the optimistic check (`version_conflict`, 409).

* `*_many` targets take `keys` **or** `filter` (exactly one). An empty filter, or one that trivially matches
  every row, is `invalid_operation`. At most 1000 keys or items; `create_*_many` is all-or-nothing.
* Writes return the fields the caller may read; a role that can create but not read gets only the system
  columns back (the same rule as REST).
* Root fields of one mutation operation run one after the other, each in its own transaction (the GraphQL
  execution model); one failing does not undo the earlier ones. Use a bulk mutation when you need all-or-nothing.
* Scope checks, validation and presets are the permission's, applied after the write inside the transaction, exactly
  like REST: a write that would produce a row outside the caller's filter is `403 forbidden` and rolled back.
* `delete_article` on a missing or invisible item is the error `not_found` (REST: 404). `article(id:)` on the same
  returns `null` (REST: 404); the parity helper treats these as equal.

## Errors

Failures are GraphQL errors with a machine-readable code, the same code and HTTP-equivalent status REST uses:

```json
{
  "data": {"article": null},
  "errors": [{
    "message": "<same message as REST>",
    "path": ["article"],
    "extensions": {"code": "field_not_allowed", "status": 403}
  }]
}
```

`extensions.code` takes the values of the table in [api-phase1.md](api-phase1.md#errors) (`forbidden`, `unauthenticated`,
`field_not_allowed`, `validation_failed`, `invalid_value`, `limit_exceeded`, `conflict`, `not_found`, ...); `extensions.status` is
the status REST would answer with. `details` is present when REST has it. In addition:

| Code | When |
| ---- | ---- |
| `invalid_request` | the document does not parse or validate against the schema (unknown field, wrong argument type, missing variable) |
| `query_too_deep`, `query_too_complex` | a [limit](#limits) was exceeded |

The transport status is `200` for anything that was executed (GraphQL convention), also when a field failed. A request that cannot start is a
non-200 with the same `{"errors": [...]}` body: `401` for a bad credential, `400` for a wrong content type, a body
that is not a GraphQL request or an empty query. Unexpected failures are `internal_error` with the message `internal error`
(details only in the server log).

A failed field is `null` and its error carries the `path`; root fields are nullable so that one failing field does not null out the
whole `data`, and the other root fields are still returned.

## Limits

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_GRAPHQL_MAX_DEPTH` | `10` | Deepest allowed selection (a field and its sub-selections count by nesting level; introspection is exempt). `query_too_deep`. |
| `OCHNA_GRAPHQL_MAX_COMPLEXITY` | `100000` | One point per selected field, multiplied by the `limit` (default 100) of each list it is nested in. `query_too_complex`. |

The check runs on the parsed document before anything executes, with fragments expanded once each (no exponential
blow-up from fragment spreads); an expansion of more than 100000 selections is `query_too_complex` as well. The body size limit
(`OCHNA_BODY_LIMIT_BYTES`) applies, and so do the per-list `limit` and the relation row cap. See
[configuration.md](configuration.md#graphql).

## Introspection

`__schema` and `__type` are answered by the engine. By default (`OCHNA_GRAPHQL_INTROSPECTION=app_access`) only callers who may
also read `GET /schema` and `/openapi.json` (an authenticated role with app access, or an administrator) may use them; an anonymous caller
gets `unauthenticated`, other callers `forbidden`, so GraphQL does not disclose more of the data model than REST. Set `on` to
serve everyone (public APIs, tooling) or `off` to refuse everyone. The schema describes the whole data model, not the caller's
permissions: a field the role cannot read is in the schema and fails with `field_not_allowed` when selected. `__typename` is always allowed.

## Playground

`GET /graphql` is `404 not_found` unless `OCHNA_GRAPHQL_PLAYGROUND=true`, in which case it serves a GraphiQL page (loaded from the
unpkg CDN, for development; put the token in its header editor). Leave it off in production.

## Differences from REST

* GraphQL has to name its fields: there is no "all readable fields" (`fields=*`); the introspected schema lists them.
* `get` of a missing or invisible item is `null` (data), REST is `404`.
* Unknown fields, wrong types and missing arguments are caught by GraphQL validation (`invalid_request`) before they reach the permission
  layer, where REST answers `422 unknown_field` or `400 invalid_value`. For values the schema accepts, the codes are identical.
* Relations exist only as conventions (above).
* `integer` values are `Int` (64-bit in this engine); `bigint` is the `BigInt` scalar.

`ochna_graphql::parity` runs one logical operation through both protocols and compares the outcomes; see the
[crate README](../crates/ochna-graphql/README.md#the-parity-helper).
