# ADR-018: Flex gaps closed: unique attributes, promotion to typed, relations; hybrid left as a proposal

- **Status:** Proposed
- **Date:** 2026-12-08
- **Deciders:** core team

## Context

[ADR-008](008-flex-eav-service.md) and its first server slice ([flex.md](../flex.md)) shipped Flex collections with four
known gaps: no unique fields, no way to change a collection's mode, no relations to or from flex collections, and no hybrid
mode. This ADR records how the first three were closed and what the design for the fourth is. The constraints that shaped it:

- Flex data live in their own database ([ADR-008](008-flex-eav-service.md), [ADR-016](016-resilience.md)). There is **no
  transaction across the two databases**, and the flex database may be unreachable while the main one is fine.
- The main registry is the source of truth for declared fields; the flex registry is a mirror written in the registry
  transaction by `FlexHook`. The registry must never disagree with the tables.
- Every read and write goes through the one enforcement point (permissions, workflow visibility, activity log, revisions),
  whichever store holds the data.
- A typed `UNIQUE` is a PostgreSQL unique index; clients see `409 conflict` with the constraint named `c_<collection>_<field>_key`.

## Decision

### 1. Unique attributes: partial unique indexes on the value tables

`unique: true` is now accepted on flex fields. Each unique attribute gets a **partial unique index** on its type's value table:

```sql
CREATE UNIQUE INDEX flex_u_<attr_id> ON flex_v_<type> (value) WHERE attr_id = <attr_id>
```

- The attribute has a stable integer id, so the index name survives a rename of the field. The flag is stored in
  `flex_attributes` and in `flex_attribute_versions` (migration `0003_unique.sql`).
- The index is created and dropped **in the same flex transaction** as the flag change: define with `unique`, `alter` turning it
  on or off, a type change (the index moves to the new type's table), `retire`, and dropping the collection. A missing index is
  recreated by `ensure_unique_indexes` at startup (the existing non-destructive reconcile).
- Turning unique on over duplicate values fails in `CREATE UNIQUE INDEX` and the whole schema change is refused with `409
  conflict`, registry untouched. While the index builds it holds a `SHARE` lock on the value table, which blocks writers of
  that type (all collections) for the duration; this is the price of enforcing in the table rather than in application code.
- A violation surfaces as the same `409 conflict` as in a typed collection. The engine maps the constraint `flex_u_<id>` to the
  typed name `c_<collection>_<field>_key` before it leaves the engine, so the error body is identical.
- NULL means "no row" in a value table, so several entities without a value never collide, as with a typed `UNIQUE`.
- Known limit, same as typed: a btree entry larger than about 2.7 kB is refused by PostgreSQL (a very long unique string).
- A `unique` and `nullable: false` attribute with a default cannot be backfilled over more than one existing entity (every
  entity would get the same default); the schema change is refused.

Because enforcement is the database's, concurrency is correct by construction: racing creates or updates of one value have one
winner and the rest get `409` (tested at the engine and over HTTP, including turning unique on while writers run).

### 2. Promotion of a flex collection to typed: one registry transaction

`PATCH /schema/collections/{name}` with `{"mode": "typed"}` promotes the whole collection (single attributes cannot be promoted:
a collection is one mode). The planner classifies it **`rewrite`** (confirmation required: `409 confirmation_required` without
`?confirm=true`); the plan is `promote_collection`, `create_table`, `add_index` (the data move has no SQL). Typed to flex is not
supported (`422 validation_error`), and promoting a typed collection is a no-op.

The protocol, which is the hard part because two databases cannot commit together:

1. **Preflight** (before the registry transaction opens): the flex database must be reachable (else `503
   database_unavailable`), and the collection must have **no inferred attributes** (they are not in the main registry, so they
   would have no column; declare them first, else `422`). Change sets cannot promote.
2. **Fence.** In the registry transaction the flex collection row is locked `FOR UPDATE` in a flex transaction that stays open.
   Flex writers take `FOR SHARE` on that row, so writers wait; readers are not blocked. The lock is held across the main commit.
3. **Copy.** After the planner's DDL creates `c_<name>` the data are copied in batches of 1000 with `jsonb_to_recordset` on the
   registry transaction, from the canonical records the flex engine produces (ids, `created_at`, `updated_at`, workflow columns,
   decimals as exact strings). Row counts are compared before commit; any mismatch or constraint failure (for example a
   not-null that flex let through as absent) aborts everything with a precise error.
4. **Settle.** The schema service calls `FlexHook::settle` with the outcome. On commit the flex data and registry rows are
   deleted and the lock released; on rollback the flex side is simply released, unchanged. A failed cleanup after a successful
   commit leaves an **orphan** flex collection that nothing reads (the registry says typed); it is harmless and is
   overwritten if the name is reused. A **watchdog** releases the lock after 120 s if the registry side never reports back (a
   cancelled request), so a stuck promotion cannot block writers forever; the data are still there in that case.
5. The change is announced to other nodes by the usual `NOTIFY`. A node whose snapshot is stale may, for a moment after the
   commit, route a write to the flex side of a collection that no longer exists there: it gets `404`, never a lost write. The
   test with writers racing the promotion checks that **no acknowledged write is lost**.

Revisions, activity log, workflow state and permissions are keyed by collection name and item id, which are unchanged, so they
carry over (tested).

Not done: promoting while the collection is huge is one long transaction (the copy is in the registry transaction), there is no
online/incremental variant, and there is no way back to flex.

### 3. Relations between flex and typed collections: the existing convention, everywhere

Relations stay **by convention**, as in GraphQL for typed collections: a `uuid` field `<collection>_id` references that
collection (many-to-one named `<collection>`), and the other side sees a one-to-many `<source>_by_<fk>`. This now works in
every combination of modes (typed-typed, flex-typed, typed-flex, flex-flex) because the GraphQL loader reads related rows through
the enforcement point, batched (one read per relation per request).

- **REST** gains `?expand=a,b` on `GET /items/{collection}` and `/items/{collection}/{id}`, implemented the same way (one
  batched read per expanded relation, through the enforcer, with the caller's own permissions, field list, row filter and
  workflow visibility on the *related* collection). One level only. A relation the caller may not read fails the request
  with `403` (REST has no per-field errors; GraphQL reports it on the field).
- **No foreign keys.** Across databases a constraint is impossible, and between a flex and a typed table there is nothing to
  reference. Integrity is not enforced for any relation that touches flex (dangling ids read as `null`/empty). Typed-typed
  relations keep the same convention-only semantics as before.
- Permissions, row filters, field lists **and workflow visibility** (a draft author is invisible to a reader) of the related collection
  are tested on REST `expand` and GraphQL in every combination of storage modes (`flex_relations.rs`).
- Promotion keeps relations working (tested: either side promoted, expand and GraphQL answer the same afterwards).

Not done: **SOAP** has no relation traversal (it has none for typed either), **filters across a relation** (`author.name`) are
not available on REST or GraphQL for any mode, and `expand` is not nested.

### 4. Hybrid mode: designed, not built

Hybrid is deferred because it needs a cross-database write and the three parts above were the priority. The design, for a
later slice:

- The typed table `c_<name>` holds the declared core fields; `flex_entities` rows with the **same id** hold the extras.
- Reads page the typed rows and fetch the extras with `id = ANY(...)` from Flex, then merge. A filter or sort on a flex field
  runs in Flex first and becomes an id set pushed into the typed query, so such queries need a mandatory limit (large id sets
  do not scale) or a different strategy.
- Writes are a **saga**: write the typed row in the main transaction, then the flex row; a failure on the second step compensates
  the first, and a crash between them needs a reconciler that finds typed rows without extras. This is the weak point: unlike
  promotion there is no moment when both sides can be locked, and unique constraints across the two stores are not possible.
- The promotion protocol above is the prerequisite: a hybrid collection is a typed one that keeps a flex part, so
  "promote an attribute" becomes a column add plus a backfill using the same copy and settle machinery.

### 5. OpenAPI: the storage mode is visible

Component schemas of collections carry the extension `x-ochna-mode: "typed" | "flex"`, and read operations document the
`expand` query parameter. The admin and the JS SDK types/codegen know `mode`, `infer_attributes` and `max_attributes`.

## Consequences

- Unique on flex costs DDL in the flex database and a `SHARE` lock on a value table while an index builds. The number of
  indexes grows with the number of unique attributes (one per attribute, partial). Promotion turns them into ordinary
  `c_<name>_<field>_key` indexes.
- Promotion is correct and tested against failures (a failed copy, an unreachable flex database, racing writers, a second node) but
  it holds a lock and a transaction for the duration of the copy. A very large collection should be promoted in a quiet period.
  The orphan on a failed cleanup and the 120 s watchdog are deliberate trade-offs for not having a distributed transaction.
- Relations on flex have no integrity guarantee, and REST `expand` makes the cost of a relation visible as one extra read per
  expansion. Deleting a referenced item does not cascade.
- Hybrid stays a design: anyone needing typed columns plus free-form extras must today use a typed collection with a `json`
  field, or a flex collection with declared attributes.
- The storage mode is part of the contract, so clients and tools can tell where an item lives.

## Alternatives considered

- **Unique in the application (check then write):** races under concurrency; the database index is the only correct answer.
- **A shared unique table (`flex_unique(collection, attr_id, value)`):** one more write per unique value, a second
  source of truth to keep in step, and it cannot express type semantics (decimals, timestamps). Rejected for the partial index.
- **Promotion by dual write or by an external migration job:** leaves a window where the registry and the tables disagree.
  Rejected: the registry transaction is where the decision belongs, and the lock held across the commit is what keeps the
  copy exact.
- **Promoting single attributes:** would give a collection two stores for one item, which is hybrid mode; done properly it is
  part of the hybrid design above.
- **Relation field types with real foreign keys:** a new field type and a different plan class (constraints), impossible across
  the flex boundary; the convention keeps one mechanism that works in every mode combination.
