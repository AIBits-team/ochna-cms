# ADR-017: Content versions: a pending draft version of a published item

- **Status:** Proposed
- **Date:** 2026-12-08
- **Deciders:** TODO

## Context

[ADR-013](013-content-workflow.md) gave items a status, but an item is one row: editing a
published item changes what the public sees at once, and the only way to prepare a change in private is to unpublish
the item or to keep a second item by hand. ADR-013 listed "no second version of a published item" as its first gap.
Editors expect the opposite: edit a live page, review it, then publish the change (now or at a given time) while the
published version stays live in between.

Forces: readers (REST, GraphQL, SOAP, MCP) must never see unpublished content, by any route (get, list, filter, sort,
count); the same rules must hold for every protocol, so the work belongs in the enforcement point ([ADR-003](003-operation-ir-and-protocol-adapters.md));
saving, publishing and discarding must be audited with revisions ([ADR-009](009-revisions-and-activity-log.md));
several nodes write to one database, so two people (or two nodes, or the scheduler) must not publish the same pending
version twice nor overwrite each other's edits silently; the schema can change while a draft exists; collections that
did not opt in must behave exactly as before.

## Decision

1. **Scope.** Typed collections with `workflow: draft_publish`. A **published** item that is edited gets a pending
   *draft version*; an item that is a draft or archived is edited in place, as in ADR-013 (it is already invisible).
   Flex collections keep the ADR-013 behaviour (see Consequences).
2. **Storage: one shared table, a sparse patch.** `ochna_item_drafts(collection, item_key, version, patch jsonb, created_at,
   updated_at, created_by, created_kind, updated_by, updated_kind, on_behalf_of)` with primary key
   `(collection, item_key)`: at most one pending version per item. `patch` holds only the fields the editor changed
   (including nulls); the published row is never touched by an edit, so every existing read path, index, filter and
   sort sees published content only, with no change and no risk of leaking a draft. The table lives in the audit
   migrations (step 2 of `ochna-audit`), not in a collection's table, so a schema change on `c_post` never has to
   rewrite it. A sparse patch (and not a full copy) means a field added later is simply absent from an old draft and a
   field the editor did not touch follows the published row until the draft is published.
3. **Version token.** `version` is a `bigint` from one Postgres sequence, assigned on every save. It only grows and is
   never reused, so a token from before a publish can never match a later draft with the same content. It is opaque to
   clients.
4. **Saving is an `update`, validated as an update.** The caller needs the `update` permission; its field allow-list, row
   filter, presets, `validation` and the post-write row filter apply. To validate without copying that logic, the
   enforcer runs the real update inside a `SAVEPOINT`, reads the result, and **rolls the savepoint back**: types,
   unique constraints and check constraints are the database's own answer. The answer to the caller is the item as it
   would be with the draft applied. Bulk updates (`keys` / `filter`) split into published items (saved as drafts) and
   the rest (written), in one transaction.
5. **Reading.** `version: published` (default) is exactly the old read path. `version: draft` returns the published row
   overlaid with the patch; it needs `update` or `publish` on the collection (`403 forbidden` for readers, `401` for
   the public) and applies the union of those permissions' row filters. Items without a pending version read as the
   published item. Filtering and sorting in draft mode run against the published row (documented gap, below). The
   description of a pending version (`{id, version, created_at, updated_at, created_by, updated_by, changed_fields}`)
   is a separate read.
6. **Concurrency.** All draft operations on an item first lock its published row (`SELECT ... FOR UPDATE`, in id order
   for bulk calls), which serialises REST, GraphQL, SOAP, MCP, change sets and the scheduler on every node. On top of
   that, update, publish and discard take an optional `expected_draft_version` (`0` means "no pending version"): if
   it is not the current version the answer is `409 version_conflict` with `details {expected, current}` and nothing
   is written. Without it a save merges its fields into the pending patch (last writer wins per field, nobody's other
   fields are lost); publish and discard act on whatever is pending.
7. **Publish applies the draft.** `publish` on a published item with a pending version runs an update of the patch on
   the published row, deletes the draft, sets `published_at` and clears `publish_at`, and logs `item.publish` with a
   revision (delta = what went live) in the same transaction. Publishing an item with nothing pending is the ADR-013
   no-op. Two nodes publishing the same draft: the second blocks on the row lock, finds no draft, and answers the
   published item (or `409` if it expected the draft). The patch is re-validated when it is applied; if the schema
   changed so that it no longer fits, `422 draft_invalid` is returned, nothing changes, and the editor can save a
   corrected version or discard it.
8. **Update vs publish.** Saving a pending version needs `update`; making it live needs `publish` (and, for agents,
   autonomy level `publish`). A role with only `publish` can read the pending version and publish or discard it but
   cannot edit it. Discarding needs `update` or `publish` (inside their row filters). An agent below level `publish`
   can therefore change published content only as a pending version that a person (or an agent at level `publish`)
   has to make live.
9. **Discard.** `discard` deletes the pending version, clears a schedule that was for it, logs `item.draft_discard`, and
   answers the published item. It is idempotent.
10. **Unpublish and delete.** Unpublishing a published item that has a pending version **folds the draft into the
    item** (the item goes to `draft`/`archived` with the latest edits; nothing is lost and nothing is silently dropped).
    Deleting an item (single or bulk) deletes its draft in the same transaction. Restoring from revisions is
    unchanged.
11. **Scheduling.** `publish_at` is allowed on a published item exactly when it has a pending version (`409 invalid_state`
    otherwise, as ADR-013's rule for published items without a draft). The scheduler's claim query also selects
    `status = 'published'` rows with a pending version whose `publish_at` is due, in the same `FOR UPDATE SKIP LOCKED`
    transaction that applies them, so with two nodes a pending version is published exactly once. A manual publish
    consumes the schedule. Discarding clears it. A scheduled `unpublish_at` folds a pending version in (point 10).
12. **Audit and revisions.** New activity actions `item.draft` (a save) and `item.draft_discard`. A draft save writes a
    revision whose `data` is the item with the draft applied and whose `delta` is what this save changed, so the history
    shows the editing; the log is append-only as before, so publishing never rewrites it. Change sets: an `item_update`
    on a published item saves a draft (logged with the change-set id) and a `publish` operation applies it; the plan
    marks that publish **irreversible** (its previous published content is in the revisions, not in a stored inverse).
13. **Schema changes.** Dropping a field removes it from every pending patch of the collection; renaming rewrites its key;
    dropping the collection or turning its workflow off deletes its pending versions (turning it off is already
    `destructive`; the plan says so). A type change or a new constraint is not rewritten: a draft that no longer fits is
    reported by `draft_invalid` at publish time (point 7). Adding a field changes nothing.
14. **Surface.** REST: `?version=published|draft` on `GET /items/{c}` and `/{id}`; `GET /items/{c}/{id}/draft` (the
    description) and `DELETE /items/{c}/{id}/draft` (discard); `?expected_draft_version=N` on `PATCH /items/{c}/{id}`,
    `POST .../publish` and `DELETE .../draft`; `meta.draft.version` in the answer of a `PATCH` that saved a draft.
    GraphQL: the `version: ItemVersion` argument (`PUBLISHED`, `DRAFT`) on the get and list fields, `{c}_draft(id)`,
    `discard_draft_{c}(id, expected_draft_version)`, and `expected_draft_version: BigInt` on `update_{c}` and
    `publish_{c}`. SOAP: `version` in get and list, the operations `draft_{c}` and `discard_{c}`,
    `expectedDraftVersion` on update and publish; the WSDL, XSD and OpenAPI describe all of it. All three go through
    the same `Enforcer` methods; the protocol-neutral IR gained `ItemVersion` and `WorkflowOp::Publish { expected_draft_version }`.

## Consequences

* A published item can be edited without any reader seeing the change, reviewed (`?version=draft`), published now, at a
  time, or discarded, with an audit trail and an optimistic check against lost updates.
* Reads of published content are unchanged; there is no extra join or filter on the hot path. The cost is borne by
  draft saves, which take a row lock and run a savepoint dry-run.
* One pending version per item (no branches, no named versions). Two editors share it; the optimistic check is how
  they notice.
* **Not done:**
  * Flex collections keep a single version: an edit of a published flex item changes it at once, and
    `?version=draft` answers `501 not_supported`.
  * `filter` and `sort` in draft mode use the published row's values (the overlay is applied to the rows returned),
    so a draft-mode list is not a reliable way to search drafts.
  * Bulk update by `filter` / `keys` is limited to 1000 matched items per call when the collection has a workflow.
  * No field-level merge conflict detection: without `expected_draft_version` two editors editing the same field
    overwrite each other (last write wins); with it the second gets `409`.
  * No per-locale or named versions, no approval flow for a person's pending version (people with `publish` publish),
    no admin UI for any of this, no MCP tool for drafts (MCP reads published content; its read tools do not take
    `version`).
  * Restoring an old revision as a draft is not offered; the revision's data can be saved with an ordinary update.
  * A type change that no longer fits a pending patch is found at publish time, not at schema-change time.
* The change-set `publish` operation of an already published item cannot be undone by `undo` (the plan says so).

## Alternatives considered

* **A second row per version in the collection's table (`version_of`, `is_current`).** Every query, unique
  constraint, index, foreign key and flex mirror would need to know to exclude non-current rows; one missed filter leaks
  a draft. Rejected: the shared side table cannot leak because no read path looks at it unless asked.
* **A full copy of the item in the side table.** Simpler to apply, but then a field the editor never touched is frozen
  at the value it had when the draft was started, and a schema change has to migrate whole documents. The sparse patch
  keeps untouched fields live and makes drop/rename a key edit.
* **Use revisions as the draft ("the latest revision is pending").** The log is append-only (ADR-009); mixing state into
  it would make "what is pending" a scan and break the property that history is never edited.
* **Optimistic check by `updated_at`.** Timestamps tie or go backwards across nodes. A sequence is exact and cheap.
* **Last-writer-wins only.** Simplest, but it loses edits silently; the token is optional so clients that do not care
  pay nothing.
