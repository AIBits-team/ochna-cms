# ADR-008: Flex service: EAV storage engine, JSONB projection, socket connectivity

- **Status:** Proposed. Slice 1 (engine) and slice 2 (collection modes, REST/GraphQL/SOAP/OpenAPI, see "Slice 2" below) are implemented.
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

[ADR-001](001-storage-modes.md) deferred "Flex" (entity-attribute-value storage for dynamic,
sparse content) to Phase 2 and said it would be a separate service. The product owner confirmed
the direction ("I still want EAV model for flexibility, as a service") and asked for a socket to
the database for the fastest changes. This ADR records the storage engine built in the first Flex
slice (`crates/ochna-flex`), what was measured, and what is deliberately not decided yet.

Constraints that shaped it:

- The same Operation IR, filter language and `Scope` (row filter, readable/writable fields,
  presets) as the typed path ([ADR-003](003-operation-ir-and-protocol-adapters.md)) must work on
  Flex, so that the enforcement point and every protocol adapter can treat both stores alike.
- Adding, retyping or removing an attribute must not need DDL (that is the point of Flex).
- Only PostgreSQL; `sqlx 0.9` with the `tls-rustls-ring-native-roots` feature (see "Connectivity").

## Decision

### 1. A separate database, a library crate first

Flex tables live in **their own PostgreSQL database** (`OCHNA_FLEX_DATABASE_URL`), all prefixed
`flex_`, created by the migrations embedded in `ochna-flex`. The crate is a library exposing
`FlexStore`, whose `execute` / `execute_in` take exactly what `ochna_query::execute` takes
(`Operation`, `Scope`, `VarContext`) and return the same `Output`, plus a management API for
collections and attributes. The gRPC service (`ochna.flex.v1`) is a thin layer on that API and is a
later slice. Pointing Flex at the main database is not supported: both use sqlx's
`_sqlx_migrations` table with unrelated version histories.

### 2. Table layout

```
flex_collections          name PK, schema_version, infer_attributes, projection
flex_attributes           id (identity) PK, collection, name, value_type, required,
                          default_value, version, inferred, retired_at
                          unique (collection, name) where retired_at is null
flex_attribute_versions   (attribute_id, version) PK, name, value_type, required, default, change
flex_entities             id uuid PK, collection, created_at, updated_at, version, doc jsonb
flex_v_<type>             entity_id -> flex_entities ON DELETE CASCADE,
  string text integer     attr_id   -> flex_attributes ON DELETE CASCADE,
  bigint boolean decimal  value     typed (varchar(255), text, integer, bigint, boolean,
  timestamp uuid json     numeric, timestamptz, uuid, jsonb) NOT NULL
                          PRIMARY KEY (entity_id, attr_id)
```

- **One value table per type**, not one table with a column per type: every value is typed in the
  database (a `numeric` really is a `numeric`; a bad value is refused by PostgreSQL, not only by the
  application), rows are narrow, and each table has indexes of the right type.
- Attributes are **single valued**: `(entity_id, attr_id)` is the primary key. A list is a `json`
  attribute (`_contains` on it uses a GIN index).
- **NULL is the absence of a row.** Writing `null` deletes the row; `_null`, `_neq`, `_nin` and
  `_empty: true` are negated existence tests. `required` attributes always have a row (enforced on
  create, update, and when the flag is turned on, with a default backfill).
- Value rows refer to the attribute's **stable integer id**, never its name: a rename is a registry
  update plus a projection key rename, no value row is touched.
- Field types are the existing `ochna_schema::FieldType` set (`string`, `text`, `integer`, `bigint`,
  `boolean`, `decimal`, `timestamp`, `uuid`, `json`), and values are coerced by the same
  `ochna_query::coerce` code as typed collections, so a value valid in one store is valid in the other.

### 3. Indexing

| Table | Index | Serves |
| ----- | ----- | ------ |
| every `flex_v_*` | primary key `(entity_id, attr_id)` | loading one entity, FK checks, deletes |
| all but text, json | `(attr_id, value, entity_id)` | equality, ranges, `IN`, `BETWEEN`, sort, "has value", index-only scans |
| `flex_v_text` | `(attr_id, left(value, 200), entity_id)` | equality / `IN` (see below) |
| `flex_v_json` | `(attr_id, entity_id)` and GIN `jsonb_path_ops (value)` | `_contains` on documents |
| `flex_entities` | `(collection, id)`, `(collection, created_at, id)` | collection scans in id / creation order |

A btree entry is limited to roughly a third of a page, so indexing `text` by value would reject long
texts (measured on PostgreSQL 16: a 200 kB text fails with `index row requires 200016 bytes, maximum
size is 8191`). `text` is indexed by its first 200
characters and the compiler pairs every text equality with `left(value, 200) = left($n, 200)`; the
exact comparison still follows. `_starts_with`, ranges and sorting on `text` are not index-assisted
(on `string`, ranges are served by the index, but a prefix `LIKE` is not: with the cluster's
`C.UTF-8` collation the plan was a scan of the value table, as it would be with any non-`C` collation;
a `varchar_pattern_ops` index is a possible follow-up). The pattern operators (`_contains`,
`_icontains`, `_starts_with`, `_istarts_with`, `_ends_with`) scan the value rows of that type and
never touch `flex_entities`; a trigram index (`pg_trgm` is in PostgreSQL's contrib) is a possible
follow-up, deliberately not added now.

### 4. Attribute registry, versions, inference

- Each attribute has a **version**, incremented by every change of its name, type, `required` flag or
  default; `flex_attribute_versions` keeps the history (`defined`, `inferred`, `type`, `rename`,
  `default`, `required`, `retired`, comma separated when one call changed several things). The
  collection's `schema_version` is bumped by every registry change.
- **Retiring** an attribute deletes its values and projection keys, keeps its history, and frees the
  name; a later attribute of the same name is a new attribute with a new id.
- **Type changes convert the stored values in the same transaction** (rows move to the new type's
  table, the projection is updated) or are refused with `conflict` and change nothing. Allowed:
  `string`/`text` to each other and to every scalar type (values must parse; timestamp text is parsed
  by PostgreSQL, which is more lenient than the API's RFC 3339 rule), every scalar to
  `string`/`text`, `integer`/`bigint` to each other (range checked) and to `decimal`, `decimal` to
  `integer`/`bigint` when every value is integral. `json` can neither be left nor entered.
- **Inference** is a per-collection option (`infer_attributes`, default on): a write that names an
  unknown attribute defines it from the JSON value (`bool` to `boolean`, integer to `bigint`, other
  number to `decimal`, string to `string` or `text` over 255 characters, array/object to `json`;
  `null` defines nothing). A string is never guessed to be a uuid or timestamp: declare those. The
  first definition wins; later writers are coerced to it and fail with `invalid_value` if they cannot
  be. Names must pass the same validation as typed field names. Inference runs in its own short
  transaction before the write; with `infer_attributes = false` unknown names are `unknown_field`.
  Attributes the caller may not write (`writable_fields`) are never inferred.

### 5. How filters, sorts and counts compile

For an attribute `A` in value table `V` (all identifiers come from constants and the registry's
integer ids; every value is a bind parameter):

```
{A: {_eq: x}}      EXISTS (SELECT 1 FROM V v WHERE v.entity_id = e.id AND v.attr_id = <A> AND v.value = x)
{A: {_neq: x}}     NOT EXISTS (... v.value = x)       -- an absent value is "not x"
{A: {_null: true}} NOT EXISTS (... no value row ...)
_in _lt _lte _gt _gte _between _contains ...  EXISTS (... <predicate on v.value> ...)
_nin _empty:true  negated EXISTS, like _neq
_and _or _not     AND / OR / NOT of the above; two-valued, so NOT is exact
id, created_at, updated_at   plain predicates on flex_entities
```

The operator/type compatibility rule is the typed compiler's own (`ochna_query::check_operator_for`,
exposed by this slice), so the same filter is accepted or refused with the same error code in both
stores. The same rule for NULLs holds: `_neq`, `_nin` and `_not` include entities without a value.

- **Sort.** Sort keys on system columns use `flex_entities`. A sort by several keys `LEFT JOIN`s
  one value table per attribute key. A sort by exactly **one attribute** (the common listing) is
  planned differently so PostgreSQL can walk `(attr_id, value, entity_id)` in order and stop after
  `offset + limit` rows: entities with a value (index order, ties by id through an incremental sort) and
  entities without one are queried separately and merged; PostgreSQL's NULL ordering (NULLs largest)
  decides which group comes first, as in the typed path, and the group that comes second is only
  evaluated when the first cannot fill the window. A `required` attribute has no second group.
  Ties are always broken by ascending `id`.
- **Pagination** is `LIMIT/OFFSET` as in the typed path. **`total_count`** is a separate
  `count(*)` over the same predicate, in the same `REPEATABLE READ` snapshot as the page.
- **Scope.** The row filter is ANDed into reads and into the target of updates and deletes (rows
  outside it are not found, not an error); `readable_fields` limits output and also what a user filter
  or sort may reference (the scope's own filter may reference anything); `writable_fields` and
  presets (with `$CURRENT_USER`, `$CURRENT_ROLE`, `$NOW`) apply per attribute; presets may name an
  attribute that does not exist yet when inference is on; system columns are never writable. As in the
  typed path, the *enforcement point* still performs the post-write row-filter/validation checks (it
  can, because `execute_in` runs on the caller's transaction).

Parity is tested, not asserted: the same dataset is loaded into a typed collection and a Flex
collection (with and without projection) and 100+ filters (every operator on every type, nesting,
NULLs, and the refused combinations with their error codes), 24 sort definitions each in five
page windows, and single-attribute sorts of every type are compared (`crates/ochna-flex/tests/parity.rs`).

### 6. Projection

`flex_entities.doc` holds `{attribute name: canonical JSON}` (decimals as exact strings, timestamps
as RFC 3339 UTC with microseconds, uuids as text: the typed path's output format). It is
**maintained synchronously in the write transaction** (the same statements that change the value
rows), so it can never lag. It serves **reads only**: filters and sorts always run against the typed
value tables and their indexes. With `projection = false` a read assembles the page from the value
tables with one `UNION ALL` over the types that are needed (a few hundred microseconds more per page
here, see the measurements). `set_projection(collection, on)` rebuilds or drops it and doubles as a
repair; a test checks that tables and projection stay identical, including under concurrent writers.
The projection is also what makes change events cheap to emit (section 9).

### 7. Consistency model

- A write (create of up to 1000 entities, update/delete of any target) is **one PostgreSQL
  transaction** covering the entity, its value rows and its projection: all or nothing. Reads are
  single statements, or a `REPEATABLE READ` read-only transaction when two statements must agree
  (count + page, or a page assembled from value tables).
- Concurrent writers of the **same entity** are serialised by a row lock taken in id order
  (`SELECT ... FOR UPDATE`), so updates to different attributes do not lose each other (tested with 12
  writers on one entity) and bulk updates and deletes with overlapping filters do not deadlock. A
  filter target is evaluated once; an entity that stops matching between that evaluation and the lock
  may still be updated (the value-table predicates are not re-evaluated after the lock).
- **Registry changes are fenced from writes.** A writer takes `FOR SHARE` on the collection row and
  compares its `schema_version` with its cached registry (reloading on mismatch); a registry change
  takes `FOR UPDATE` on the same row. A retype can therefore never interleave with a write that still
  believes in the old type (tested with writers running during a retype: nothing ends up in the wrong
  table). Reads may use a cached registry for at most `OCHNA_FLEX_REGISTRY_TTL_MS` (default 5 s), cleared
  immediately by `LISTEN/NOTIFY` (`ochna_flex_registry`) when `FlexStore::listen` runs, so a read on
  another node can briefly use an old definition.
- A caller who runs several writes in **one transaction** (`execute_in`) holds the collection lock
  until it commits. Inference needs the lock exclusively in a second connection, so it fails fast with
  `conflict` (default wait 5 s) instead of hanging; define attributes up front in that case. Inferred
  attributes are committed even if the caller rolls back (additive, idempotent).
- **Typed and Flex data are in different databases: there is no distributed transaction.** A hybrid
  collection (below) is therefore eventually consistent between its two halves, or must be
  written with a saga (typed first, flex second, compensate on failure). This weaker guarantee was
  already anticipated in ADR-001.

### 8. Connectivity

`ochna_flex::connect` takes `OCHNA_FLEX_DATABASE_URL`. What `sqlx 0.9` (`PgConnectOptions`) accepts,
verified by tests against a real server and a real `AF_UNIX` socket:

| URL | Meaning |
| --- | ------- |
| `postgres://u@10.0.0.5:5432/flex` | TCP |
| `postgres://u@%2Fvar%2Frun%2Fpostgresql:5432/flex` | socket directory percent-encoded in the host |
| `postgres://u@localhost/flex?host=/var/run/postgresql&port=5432` | socket directory in `host=` (a leading `/` selects the socket) |
| `postgres:///flex?host=/dir&port=5432&user=u&password=p` | no authority, user and password as parameters |
| `postgres:flex?host=/dir&user=u` | libpq form; `ochna_db::normalize_database_url` adds the missing `//` |

Pitfalls found while testing: the socket file is `<dir>/.s.PGSQL.<port>`, so the URL must carry the
server's port even for a socket (a wrong port is a "No such file or directory"); `postgres://u@/db?host=...`
does not parse ("empty host"); `~/.pgpass` is honoured; `sslmode=require` works since TLS was enabled (see below).
**Peer authentication** works: with `local flex_peer root peer` in `pg_hba.conf` and the server process
running as OS user `root`, a URL without any password connects as that role, and the server reports no
client address.

**TCP + TLS is available** (decision 2026-12-08, owner): the workspace enables sqlx's
`tls-rustls-ring-native-roots`. That adds `ring` (Apache-2.0 AND ISC), `rustls`, `rustls-webpki` and
`untrusted` (ISC); the owner allowed the **ISC** licence in `deny.toml`. The `webpki-roots` variant was
deliberately not used, because it needs CDLA-Permissive-2.0; the system certificate store is used instead.
`sslmode=require` was verified against a PostgreSQL 16 with `ssl=on` (every server connection reported SSL in
`pg_stat_ssl`). A Unix socket still needs no TLS and remains the preferred path when co-located. The test suite
covers every URL form over a real Unix socket by running a tiny socket-to-TCP forwarder in the test (CI's
PostgreSQL runs in a container whose socket directory is not on the runner), and additionally connects
to the server's own socket when it is on the same machine.

### 9. Change events

Implemented: registry changes `NOTIFY ochna_flex_registry` (collection name) in the changing
transaction, so notifications are delivered only after commit. **Not implemented, designed:** entity
change events. Two options, not exclusive: (a) `pg_notify('ochna_flex_changes', {collection, op, ids})`
from the write transaction (8000-byte payload limit: ids capped, consumers re-read by id; at-most-once,
lost if nobody listens); (b) logical replication of `flex_entities`, whose `doc` column already carries
the whole entity as JSON, which gives an ordered, durable stream including deletes. (b) needs
`wal_level=logical`, a slot, and a consumer: `sqlx-postgres 0.9.1` has no replication-protocol support
(its sources do not mention replication at all), so that needs another client crate or a CDC tool.
Recommendation: (a) first for admin live-updates, (b) when durable consumers (search index, webhooks)
arrive.

## Measurements

`cargo run --release -p ochna-flex --example flex_bench` (source: `crates/ochna-flex/examples/flex_bench.rs`).
Setup: PostgreSQL 16.15 (default settings except `fsync=off`, shared buffers default), one
Firecracker microVM shared with other builds, so **numbers are noisy** (repeating a run moved single
cells by up to about 30-60 %, a couple of times more); one client, one connection, TCP loopback, 10
attributes per entity (3 string, integer, bigint, decimal, boolean, timestamp, uuid, json), `ANALYZE`d.
Four variants, each in its own database: **eav** (value tables, no projection), **eav+doc**
(projection on), **jsonb** (`(id, doc jsonb)`, expression index on the filtered attribute, hand-written
SQL, i.e. the best case for JSONB) and **typed** (a real table through the existing typed path, btree
index on the filtered column). All but jsonb go through the full Operation IR path.

Insert, batches of 500 entities (one `INSERT` statement per value table for the EAV variants):

| variant | N=10k entities/s | N=100k entities/s | size at 100k |
| ------- | ---------------: | ----------------: | -----------: |
| eav | 8,100 | 7,800 | 194 MB |
| eav+doc | 8,300 | 7,100 | 220 MB |
| jsonb | 131,000 | 117,000 | 36 MB |
| typed | 30,900 | 36,000 | 24 MB |

Reads and updates, **p50 in microseconds**, N=100k (10k in parentheses):

| operation | eav | eav+doc | jsonb | typed |
| --------- | --: | ------: | ----: | ----: |
| point read by id | 778 (608) | 184 (208) | 143 (131) | 163 (164) |
| filter `n0 = v`, 20 rows | 1,368 (956) | 363 (231) | 421 (167) | 446 (247) |
| top 20 by `n0` ascending | 1,322 (1,593) | 739 (760) | 360 (189) | 431 (406) |
| top 20 by `n0` descending (optional attribute) | **48,716** (5,059) | **59,545** (4,631) | 300 (186) | 571 (478) |
| page of 100 at a random offset | 51,824 (9,921) | 62,519 (6,530) | 96,468 (8,708) | 231,159 (25,088) |
| `count(*)` where `f0 = true` (half the table) | 19,941 (2,634) | 15,966 (2,499) | 8,529 (1,407) | 6,683 (1,267) |
| update one attribute of one entity | 895 (936) | 723 (711) | 156 (171) | 181 (211) |

Transports, one connection, alternating rounds so that load on the machine hits both equally, median of
7 round means (the round means of one run ranged over about 20 %, and 40 % for the bulk create):

| | `SELECT 1` | point read (IR) | create 100 entities x 10 attributes |
| - | ---------: | --------------: | ----------------------------------: |
| TCP loopback | 161 / 176 us | 207 / 221 us | 11.9 / 12.4 ms |
| Unix socket | 155 / 174 us | 205 / 213 us | 12.1 / 12.5 ms |

(two independent runs). A libpq client (`pgbench`, `SELECT 1`, one connection) measured 28-37 us per
statement on this machine, with TCP loopback *not slower* than the socket (28 vs 37 us simple protocol,
9 vs 14 us prepared). **Conclusion: in this environment the Unix socket does not measurably reduce
latency** (within a few percent, inside the noise); the sqlx client path costs about 150 us per round trip,
far more than the transport. The reasons to prefer a socket are operational: no listening TCP port,
no TLS needed for a co-located database, `peer` authentication without a password in configuration.
A kernel or hardware with a more expensive loopback may show a benefit; it was not measured here.

What the numbers say, honestly:

1. **EAV writes cost about 4-5x the typed path and 15x a single JSONB document** here: eight value tables
   with two indexes each and foreign keys per batch. Storage is about 8x the typed table and 5x the JSONB
   table (a tuple header and two index entries per value). If write volume or size is the constraint, EAV is
   the wrong tool; that is the price of flexibility.
2. **Without the projection, whole-entity reads are 4-5x slower** than typed (point read 0.6-0.8 ms vs
   0.16 ms; a 100-row page is similar to the other variants because everything else dominates).
   **With the projection they match typed and JSONB** (0.18 ms), at about 10 % more write time and size.
   The default is therefore projection on.
3. **Filters on an indexed attribute are competitive** (eav+doc 0.23-0.36 ms against typed 0.25-0.45 ms),
   because the `(attr_id, value, entity_id)` index is a good index.
4. **Sorting by one attribute is index-ordered and fast, except `DESC` on an optional attribute**:
   the NULL group sorts first, and proving that no entity lacks the value is linear in the collection
   (5 ms at 10k, 49-60 ms at 100k). Ascending sorts do not have this cost (0.7-1.3 ms at 100k); descending
   on a `required` attribute takes the same path as ascending (covered by a correctness test, not
   benchmarked), and `created_at` sorts use `flex_entities`' own index (not benchmarked either).
   Mitigations, none done: declare the attribute `required`, promote it to a typed column (the intended
   escape hatch), or offer `NULLS LAST` for descending sorts (it deviates from the typed path's behaviour,
   so it would be an explicit opt-in). With the plain `LEFT JOIN ... ORDER BY` this slice started with,
   every attribute sort, ascending too, cost the full-collection price (11 ms at 10k and 51 ms at 100k
   in `EXPLAIN ANALYZE`).
5. **`count(*)` over a large fraction is 2-3x the typed table**; counting through the EAV value table
   scans a table 6x as wide as the attribute needs.
6. By-the-way finding in the typed path (not touched here): a page at a random offset is 2.4-4.5x slower
   than the other variants at 100k rows (231 ms against 52-96 ms), probably because each row's JSON
   expression is computed before `OFFSET` discards it (not investigated).

## Consequences

- Flex content can be filtered, sorted, paginated and counted with the same language and the same
  permission model as typed content, and adding, retyping or retiring an attribute is a transaction on
  a few rows (plus a bulk conversion for a type change), not DDL.
- The cost is measured above: slower and larger writes, a linear cost for descending sorts on optional
  attributes, and counts over large fractions. Use Flex where flexibility matters more than write
  throughput, keep the projection on, and promote hot attributes (next slice).
- A new database (and a migration history) to operate; a socket or network hop between the main database
  and Flex data; no cross-store transaction.
- The default `infer_attributes = true` is convenient and can grow a collection's attribute set
  without review (every distinct key a client sends becomes an attribute, up to the same name rules as
  typed fields). Slice 2 therefore defaults it **off** for collections created over HTTP, makes it a per-collection
  setting and adds the cap `max_attributes` (default 256, as for typed fields; see "Slice 2").
- The Phase 2 roadmap item "Flex service" is **integrated in the server** (slice 2) for collections; hybrid collections,
  promotion and the gRPC service are not built.

## Slice 2: flex collections in the server (implemented)

Details and user-facing behaviour are in [docs/flex.md](../flex.md); the decisions, in short:

- **`mode` (`typed` | `flex`) is part of `CollectionDef` and the registry** (`ochna_collections.mode`, with `infer_attributes` and
  `max_attributes`; the migration defaults existing rows to typed). It is fixed at creation: the planner refuses a mode change.
  The planner marks every operation of a flex collection `flex` (registry only, no SQL, reported as such in dry runs) and keeps the
  typed classification (`instant` / `rewrite` / `destructive`, so type changes and drops still need `confirm`).
- **The main registry stays the source of truth for declared fields.** Each declared field is mirrored as an attribute
  (`define` / `alter` / `retire`) by a hook (`ochna_schema::FlexHook`, implemented by `ochna-server::flex`) that runs **inside the registry
  transaction**, after the registry rows and before the commit: a flex refusal rolls the registry change back. The flex side
  commits first, so a failed registry commit leaves it ahead; startup reconciliation creates what is missing (non-destructively).
  Cross-node propagation is the unchanged schema `NOTIFY`/snapshot mechanism plus the flex registry's own notification.
- **A backend per collection in the enforcement point.** `Enforcer` resolves the storage backend of the collection from the snapshot
  (`Typed(main pool)` or `Flex(FlexStore)`); permission resolution, `Scope` construction, the post-write checks (`execute_in` on
  a transaction of the backend's own pool) and the error mapping are shared. The adapters needed no change. The check that a flex
  write is rolled back when it leaves the scope is the same code path as for typed.
- **Configuration.** `OCHNA_FLEX_DATABASE_URL` opens the flex pool at startup; unset means flex is off (no pool, creating a
  flex collection is `422 flex_not_configured`, existing flex collections answer `503 flex_unavailable` on that node).
- **Parity** with typed collections is tested end to end (REST permission matrix, GraphQL, SOAP, OpenAPI). It found one
  difference, fixed in the engine: an unknown field written by a role with a `writable_fields` list was `field_not_allowed` in flex and
  `unknown_field` in typed; flex now answers `unknown_field` unless inference is on.
- **Attribute cap and inference.** `max_attributes` counts live declared and inferred attributes and is enforced where an attribute
  is defined (`limit_exceeded`); `infer_attributes` defaults to off over HTTP.
- **Not in slice 2:** relations, hybrid collections, promotion to typed, unique fields on flex (the last three and relations are done in [ADR-018](018-flex-unique-promotion-and-relations.md)), inferred attributes in the registry
  (and so in GraphQL/SOAP/OpenAPI), admin UI and SDK support for the mode.

## Deferred (and what the design already provides for it)

- **Collection modes `typed` / `flex` / `hybrid` in the schema registry.** *Slice 2 did `typed` and `flex`; `hybrid` remains (design in [ADR-018](018-flex-unique-promotion-and-relations.md)); unique attributes and promotion to typed are done there.* The original design: `CollectionDef` has no mode
  today. Design: add `mode` to `ochna_collections`; for `flex` the planner emits no `c_<name>` DDL and the
  collection's fields are mirrored as attributes (`define_attribute` / `alter_attribute` / `retire_attribute`,
  idempotent), the main registry staying the source of truth; for `hybrid` the typed table holds the core
  fields and `flex_entities` rows with the **same id** hold the extras.
- **REST `/items` on flex collections.** *Done in slice 2 (see above).* The original design: `Enforcer` called `ochna_query::execute`/`execute_in` against
  `SchemaService::pool()`; it needs a small backend choice per collection (typed pool vs `FlexStore`), with
  `execute_in` on a transaction of the flex pool for flex collections. `check_written` (the post-write
  row-filter and validation counts) already works through `execute_in`, so the checks carry over. Not done in
  this slice because it needs the mode in the schema registry first and touches shared server files.
- **Hybrid reads and writes.** Reads: page the typed rows, fetch the extras by `id = ANY(...)` from Flex and
  merge in the service; filters on flex fields run in Flex first (an id set) and are pushed into the typed
  query as `id IN`, so large result sets need a limit or a different strategy. Writes: saga, as above.
- **Promoting a flex attribute to a typed column** (*done for a whole collection in [ADR-018](018-flex-unique-promotion-and-relations.md)*): add the column, copy values in batches by id, switch the
  field's storage mode in the registry, retire the attribute. The attribute registry and the id-keyed value
  rows make the copy a straightforward `INSERT ... SELECT`.
- gRPC `ochna.flex.v1`; entity change events (section 9); unique constraints on attributes (*done in ADR-018 with a partial unique
  index per attribute*); multi-valued attributes; relations; trigram/full-text indexes; partitioning the value
  tables by `attr_id` (or collection) for very large installations; TLS (licence decision); an optimistic
  concurrency API on `flex_entities.version`; per-attribute `NULLS LAST` option. (The attribute cap per collection was done in slice 2.)

## Alternatives considered

- **JSONB documents only** (`(id, doc jsonb)`). It beat EAV on every measurement above (writes 15x, size 5x,
  `DESC` sorts), and a JSONB expression index equals a typed column index for filters. What EAV buys is a
  fixed physical schema in which every attribute is typed, indexed and individually queryable without DDL
  or per-attribute expression indexes, and attribute-level operations (retype with conversion, retire,
  rename) as registry operations. If the owner's reason for EAV is flexibility without schema changes, the
  projection already gives JSONB read speed; if it were write throughput, JSONB alone would be the better
  engine. This alternative remains the strongest challenger and is worth revisiting with real workloads.
- **One value table with a nullable column per type** (`value_string`, `value_int`, ...). Fewer tables and
  one primary key, but wide rows that are mostly NULL, no `NOT NULL` on the value, and one multi-purpose
  index per type. Not measured; rejected on design grounds.
- **Everything as text, cast on read.** Loses typed indexes and database-level type checks; rejected.
- **Flex tables in the main database, separate schema.** Simpler operations and a possible single transaction
  with typed tables, but it ties the Flex service's scaling, backup and failure domain to the main database,
  contradicts "as a service", and collides on `_sqlx_migrations`. Rejected for now; nothing in the code
  prevents a deployment that uses the same server with two databases.
- **A new typed table per flex attribute** (DDL per attribute). That is the typed mode with extra steps.
