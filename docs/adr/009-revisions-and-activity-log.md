# ADR-009: Revisions and the append-only activity log

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** Ochna maintainers

## Context

Phase 2.5 ("agent foundations") lets software agents change content and schema. Before any agent may write, every
change has to be attributable (who did it, for whom, from where), explainable (what changed) and reversible (what the
item looked like before). Change sets with stored inverses and one-click undo (a separate slice) build on that record.

Forces:

- Writes reach the data through three protocols (REST, GraphQL, SOAP) that all go through the single enforcement point
  of ADR-003; schema changes go through `SchemaService::apply` (ADR-002).
- A log that can disagree with the data is worse than none: a rolled-back write must leave no entry, and a committed
  write must not be able to commit without one.
- The application role usually owns its tables, so `REVOKE UPDATE, DELETE` does not stop it from rewriting history.
- Flex collections (ADR-008) live in a second database.
- Agent accounts are being added in parallel; the log must not change shape when new principals appear.

## Decision

We will add a crate `ochna-audit` that owns two tables and its own migrations (`ochna_audit_migrations`, an advisory
lock key of its own, the pattern of `ochna-auth`):

- `ochna_activity`: one row per action: `actor_kind` (`user`, `agent`, `token`, `anonymous`, `system`), `actor_id`,
  `on_behalf_of`, a dotted `action` (`item.create`, `item.update`, `item.delete`, `schema.apply`, open for more),
  `collection`, `item_key`, `change_set_id`, `ip`, and a `summary` JSONB (changed field names, `bulk: n`, the schema
  change kind and planner class).
- `ochna_revisions`: one row per item version: `activity_id`, `collection`, `item_key`, a per-item `version` (1, 2,
  ...; unique per item), the full `data` snapshot after the write (`null` for a delete) and the `delta` (the changed
  fields with their new values). Schema changes are revisions of the pseudo collection `$schema` keyed by collection
  name, with the collection definition as data and the change plus its planned operations as delta.

Both tables are append-only: triggers refuse `UPDATE`, `DELETE` and `TRUNCATE` for every role. Only an owner who
disables the triggers on purpose can rewrite history, and that is visible in the database's own audit trail.

`AuditService::record`/`record_batch` take the caller's connection. The server calls them:

- for items, in `Enforcer::write`, after the post-write permission checks, **inside the write's transaction** (typed
  collections). The revision snapshot is read on that transaction without a scope, so it holds every column. Bulk
  writes record one activity and one revision per item in three statements. Because all protocols share
  `Enforcer::write`, REST, GraphQL and SOAP are covered by one code path.
- for flex collections, in a main-database transaction that is written before and committed right after the flex
  transaction. A refused or rolled-back write leaves no entry; only a lost connection between the two commits can
  lose one entry.
- for schema changes, through a new `ochna_schema::ApplyHook` passed to `SchemaService::apply_with`, which runs inside
  the registry transaction after the change is applied and before the commit; an error rolls the change back.

The version of a revision is the item's latest version + 1. The row lock of the write (or the schema DDL lock)
serialises writers of one item; if anything slips through, the unique constraint fails the write instead of
corrupting the history.

The actor is derived from `Accountability` in one function (`Actor::from_accountability`). Until agent accounts
exist it records `user` or `anonymous`; agents and tokens will map to `agent` / `token` with `on_behalf_of` there.

REST: `GET /activity` (administrators; filters `collection`, `item`, `actor`, `actor_kind`, `action` (exact or
`item.*`), `change_set`, `since`, `until`, paging with `limit`/`offset`/`meta=total_count`), `GET /revisions/{id}`
(administrators), `GET /items/{collection}/{id}/revisions` (administrators see everything, including deleted items;
anyone else needs read permission on the item as it is now and sees only the fields that permission allows). All
three are described in `/openapi.json`.

## Consequences

- Every write costs a few extra statements (a scope-free re-read of the written rows, the latest revision for updates,
  two inserts). Storage grows with every write; there is no retention or pruning yet.
- Full snapshots make "what did this item look like at version n" and the inverse of an update a single lookup, which
  change sets and undo need.
- Revisions may contain fields a caller cannot read; the item route filters them by the caller's read permission, and
  the raw routes are admin-only.
- Changes made outside the server (direct SQL, the flex attribute inference inside the flex database) are not logged.
- `ochna-schema` gains a small public API (`ApplyHook`, `NoHook`, `SchemaService::apply_with`, `Change::name`).

## Alternatives considered

- **Database triggers on every content table:** would catch direct SQL too, but cannot see the actor, the protocol or
  the request IP without session variables, does not cover the flex database, and couples DDL of every collection to
  the log. Rejected.
- **Writing the log after commit (outbox or async):** simpler transactions, but a crash between commit and log loses
  entries and a failed log write cannot stop the change. Rejected for typed collections; it is the accepted narrow
  window for flex ones.
- **Deltas only, no snapshots:** smaller, but reconstructing a version means replaying history from version 1.
  Rejected; storage is cheaper than the complexity.
- **Revoking privileges instead of triggers:** does not bind the owning role. Rejected.
