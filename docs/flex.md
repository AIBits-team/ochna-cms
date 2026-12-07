# Flex collections

A collection is created in one of two **modes** and keeps it for its life:

| Mode | Storage | Schema changes |
| ---- | ------- | -------------- |
| `typed` (default) | one PostgreSQL table `c_<name>` in the main database | DDL, planned and classified ([api-phase0.md](api-phase0.md)) |
| `flex` | entity-attribute-value rows in the **flex database** ([ADR-008](adr/008-flex-eav-service.md), `crates/ochna-flex`) | registry changes only, no DDL |

A flex collection is served through the same protocols as a typed one (REST `/items`, GraphQL, SOAP, OpenAPI), with the
**same permission semantics**: the same roles and permissions (field lists, row filter, presets, validation), the same
post-write scope check with rollback, the same error codes. The permission model does not know which store holds the items.
That is checked, not assumed: `crates/ochna-server/tests/flex_parity.rs` runs several hundred requests (every role, reads, creates,
updates, bulk writes, deletes, hidden fields, scope violations) against a typed and a flex collection with the same fields and
permissions and compares the answers line by line (status, error code and message, body).

## Turning it on

Set `OCHNA_FLEX_DATABASE_URL` (see [configuration.md](configuration.md)) to a PostgreSQL database that is **not** the main one.
The server connects at startup, applies the flex migrations and starts listening for registry changes. Without the variable
there is no flex pool, typed collections are unaffected, and:

- `POST /schema/collections` with `"mode": "flex"` is `422 flex_not_configured`;
- the items of a flex collection that exists in the shared registry (another node has flex) are `503 flex_unavailable`;
- schema changes to a flex collection are refused (`422 validation_error`).

## Creating and changing a flex collection

```http
POST /schema/collections
{ "name": "note", "mode": "flex",
  "infer_attributes": false, "max_attributes": 256,
  "fields": [ {"name": "title", "type": "string", "nullable": false}, {"name": "meta", "type": "json"} ] }
```

- **Fields are declared as in a typed collection** (same types, `nullable`, `default`; names obey the same rules) and each
  one is mirrored as a flex *attribute* of the same name, inside the registry transaction: if the flex side refuses a change
  (for example a type conversion that fails on stored values) the registry change is rolled back and nothing changed. The
  main registry (`GET /schema`) stays the source of truth for the **declared** fields and is what GraphQL, SOAP and OpenAPI
  are generated from.
- `unique` is not supported on flex fields (a unique attribute would need an index per attribute; ADR-008 lists it as
  deferred): `422 validation_error`.
- Adding, renaming, retyping and dropping fields work as for typed collections (`POST/PATCH/DELETE
  /schema/collections/{name}/fields...`), with the same classification and `confirm` rules (a type change is `rewrite`, a drop
  is `destructive`). The difference is the cost: no DDL; a type change converts the stored values in one transaction
  (allowed conversions are listed in ADR-008 section 4), a drop deletes the values. The plan of a flex change has no SQL; its
  description starts with "flex, no DDL".
- `PATCH /schema/collections/{name}` changes `infer_attributes` and `max_attributes` ([api-phase0.md](api-phase0.md)).
- Dropping the collection deletes its items from the flex database as well.
- The schema version, the `NOTIFY` that makes other nodes reload their snapshot and the version journal work exactly as for typed
  changes; the flex registry has its own version and notification inside the flex database (ADR-008 section 7). A flex change made
  on one node is visible on the others after the usual debounce (tested with two nodes sharing both databases).

### Unknown fields, inference and the attribute cap

- `infer_attributes` (default **`false`** over HTTP; the engine's own default is on): a write that names a field the collection
  does not have is `422 unknown_field`, exactly as in a typed collection. With it on, the field is defined from the written value
  (`boolean`, `bigint`, `decimal`, `string`/`text`, `json`; never `uuid` or `timestamp`, declare those), subject to
  `writable_fields`: a role that may not write the name gets `403 field_not_allowed` and nothing is defined. Later writers are
  coerced to the inferred type (`400 invalid_value`).
- `max_attributes` (default 256, 1 to 1000) is the most attributes (declared and inferred together) a collection may have.
  Inferring one more is refused with `400 limit_exceeded` and nothing is stored; declaring one more
  (`POST .../fields` or `fields` at creation) is `422 validation_error` and the registry is left unchanged. The cap can be raised or lowered
  (not below the current number of attributes).
- Inferred attributes are stored, filterable, sortable and readable through REST. They are **not** in the main registry, so they
  do not appear in `GET /schema`, the OpenAPI document, the GraphQL schema or the WSDL (see "Other protocols"). Declare a field
  to make it part of the contract.

## Items (REST)

`/items/{collection}` is the same API as for typed collections ([api-phase1.md](api-phase1.md)): filters, `sort`, `limit`/`offset`,
`meta=total_count`, `fields`, bulk update and delete by keys or filter, batch create. What differs in behaviour:

- Values are validated and canonicalised by the same code as typed collections; decimals come back as exact strings (`"9.50"`),
  timestamps as RFC 3339 UTC with microseconds, uuids as text.
- `null` is the absence of a value; a `nullable: false` field always has one (default applied on create).
- Neither mode promises an order for results without an explicit `sort`; flex breaks ties in a sort by ascending id, typed ties
  have no defined order (the parity test therefore sorts on a unique key wherever it compares row order).
- A write is one transaction of the flex database; the **post-write scope check** (row filter and `validation` of the permission)
  runs in that transaction and rolls it back on failure, as for typed collections.
- Performance differs, see the measurements in ADR-008: writes are several times slower than typed, descending sorts on optional
  attributes are linear in the collection size, `total_count` over a large fraction is slower.

## Other protocols

GraphQL, SOAP and OpenAPI are generated from the registry snapshot and run every operation through the enforcement point
(`crates/ochna-server/src/enforce.rs`), which picks the storage backend per collection. A flex collection therefore appears in all
three exactly like a typed one (`<name>_list`, `create_<name>`..., the SOAP operations and the OpenAPI paths and component
schemas), and nothing in the adapters needed to change. `crates/ochna-server/tests/flex_protocols.rs` checks this: a GraphQL run
and a SOAP run of the same operations as a restricted role on a typed and a flex collection give identical results; SOAP reads
agree with REST; the OpenAPI schemas of both are identical apart from the name.

Known limits of that:

- Only **declared** fields exist for these adapters (see inference above).
- The OpenAPI document lists `409` ("unique constraint violated") on flex write operations even though flex has no unique fields.
- `_icontains`-style operators and the like are exposed by GraphQL per field type as for typed collections, and behave the same.

## Operations

- The flex database is a second thing to back up and migrate. Flex data and typed data are in different databases, so there is no
  transaction across them; a flex collection never references typed data (no relations, see below).
- **Mirror repair.** The flex side of a schema change commits before the registry transaction does. If the registry commit then
  fails (lost connection), the flex side is ahead. At startup the server compares every flex collection of the registry with the
  flex database and creates what is missing (the collection, declared attributes, the settings). This is deliberately
  non-destructive: it never retires, retypes or renames, and an attribute that differs from the declared field is only logged.
  A flex collection that the registry does not know but exists in the flex database is left alone (and is replaced if the same
  name is created later).
- Changing `OCHNA_FLEX_DATABASE_URL` to a different database does not move data; the startup repair would create empty collections.

## Not in this slice (out of scope, documented)

- **Relations** between collections, and **hybrid collections** (typed core fields plus flex extras on one id): the field type set has
  no relation type yet; hybrid is described in ADR-008 "Deferred".
- **Promotion** of a flex attribute to a typed column, or converting a whole collection between modes: the mode of an existing
  collection cannot be changed (`422 validation_error` from the planner).
- Unique fields, multi-valued attributes, full-text/trigram indexes on flex data, entity change events, the gRPC `ochna.flex.v1`
  service, and an optimistic-concurrency API.
- Showing inferred attributes in the schema, GraphQL, SOAP and OpenAPI.
- Admin UI support for choosing the mode (the admin SPA, its mock backend and the JS SDK do not know `mode` yet; typed collections keep working).
