# ADR-013: Content workflow: opt-in draft/publish status, a `publish` permission and scheduled publishing

- **Status:** Proposed
- **Date:** 2026-12-08
- **Deciders:** TODO

## Context

Until now every item that exists is live: a role that may read a collection sees all of it, and the
usual workaround is a user-defined `status` field plus a row filter on every permission. That is
easy to get wrong (a role without the filter leaks drafts), cannot express "may edit but may not
publish", and cannot schedule anything. Phase 2.5 left two open ends: ADR-012 plans `publish`
operations but cannot apply them ("Ochna has no publishing"), and the `draft` autonomy level can
only be a promise by the author because there is no draft state to enforce.

Forces: it must be consistent across REST, GraphQL and SOAP, so it belongs in the enforcement
point (ADR-003) and not in an adapter; it must reuse revisions and the activity log (ADR-009), agent
autonomy (ADR-010) and change sets (ADR-012) instead of inventing parallel mechanisms; collections
that do not ask for it must behave exactly as before; several nodes run the same code against one
database, so scheduled work must happen exactly once without a leader.

## Decision

1. **Opt-in per collection.** `CollectionDef.workflow` is `none` (default) or `draft_publish`, set
   when creating a collection or later with `PATCH /schema/collections/{name}`
   (`"workflow": "draft_publish"`). It is stored in the registry (`ochna_collections.workflow`).
   A collection with `none` has no extra columns, no extra filter, no extra routes, GraphQL
   mutations or SOAP operations, and its own `status` field (if any) is an ordinary field.

2. **Status model: four managed real fields.** Enabling the workflow adds `status` (`draft`,
   `published` or `archived`, NOT NULL, default `draft`), `published_at`, `publish_at` and
   `unpublish_at` (nullable timestamps) as real columns, so that filters, sorting, GraphQL types and
   the SOAP schema need no special case. Their names are reserved for a workflow collection (enabling
   it fails if a field of that name exists). They are **managed**: `create` and `update` refuse
   them (`invalid_value`); only publish, unpublish, schedule and the scheduler write them. New items
   are drafts. Enabling the workflow on a collection with items keeps them visible: the planner adds
   `status` with default `published`, then switches the default to `draft`, then builds an index on
   `status` (class `rewrite`, so `confirm` is required); creating a workflow collection and turning the
   workflow off (drops the columns, `destructive`) are classified by the same planner.

3. **Read visibility is a filter in the enforcement point.** For a workflow collection every read
   (REST list and get, GraphQL, SOAP, and the lookup behind `get`) is ANDed with: `status = published`, or
   `status IS NULL` (items of a flex collection that predate the workflow), or, for a principal that holds
   `create`, `update` or `publish` on the collection, that permission's own row filter (an unrestricted
   permission means no restriction). Administrators are not restricted. So the Public role and read-only
   roles see only published items; an editor sees drafts within the rows its editing permissions cover. The
   same function serves all three protocols. Writes are scoped by their own permission's filter as before
   (a role that may `update` or `delete` rows reaches them whatever their status); the rule keeps drafts
   out of *reads*, so grant `delete` and `update` only to roles that are trusted with drafts.

4. **A fifth permission action, `publish`.** Publish, unpublish and schedule need `publish` on the
   collection (accepted by `PUT /roles/{id}/permissions`; `filter` limits which items may be published). It is independent of `update`: a writer can edit a draft and cannot
   publish it, an editor with `publish` and no `update` can publish but not edit. Agents are capped
   by their owner and cap role as for every action.

5. **Transitions are idempotent single-item operations with bulk variants.** `publish`: any status
   becomes `published`, `published_at` is set, a pending `publish_at` is cleared. `unpublish`: a
   published item becomes `draft` (or `archived` with `to=archived` / `archive: true`) and a pending
   `unpublish_at` is cleared. An item already in the target state is returned unchanged and not logged;
   a missing or invisible item is `not_found`. `schedule` sets, clears (`null`) or leaves alone each of
   `publish_at` and `unpublish_at`; dates are RFC 3339, must lie in the future, and `unpublish_at`
   must follow `publish_at`. Bulk variants take `keys` or a `filter` and answer the items that changed.

6. **Scheduling: one background task per node, `FOR UPDATE SKIP LOCKED`, an injected clock.** Every
   `OCHNA_SCHEDULER_INTERVAL_SECS` (default 10, 0 = off) each node runs one pass. For each workflow
   collection it selects up to `OCHNA_SCHEDULER_BATCH` due rows (`status = draft AND publish_at <= now`;
   `status = published AND unpublish_at <= now`) with `FOR UPDATE SKIP LOCKED` **inside the
   transaction that updates them**, so two nodes never publish the same item twice: a node that finds
   a row locked skips it, and once the row is updated it no longer matches. There is no leader and no
   extra table. The pass takes its time as an argument (`Enforcer::run_scheduled(as_of, batch)`), which
   is how tests and the conformance suite control the clock. A scheduled unpublish returns the item to
   `draft`. An item whose date passed while every node was down is published at the next pass: late,
   never lost. A failed pass is logged and retried at the next interval.

7. **Revisions and the activity log record every transition** in the same transaction as the change
   (ADR-009): activity actions `item.publish`, `item.unpublish`, `item.schedule`, with a revision whose
   delta shows the status and date changes. The scheduler's actor is `system`; a person or agent
   publishing appears as themselves (and the agent on behalf of its owner). Undoing a publish is a
   publish in the other direction, not a revision restore.

8. **Agents and change sets.** A direct call by an agent below autonomy level `publish` is refused
   with `403 autonomy_too_low` (publish, unpublish, schedule, bulk). The change set path is the way
   such an agent asks: a `publish` operation (ADR-012) now applies. Its decision follows ADR-012
   (`publish` level auto-applies, lower levels wait for an approver), it runs with the **author's**
   permissions at apply time (the author needs the `publish` permission), and its recorded inverse is
   the opposite step, so undo works. The refusal is not repeated on that path: the set's own decision
   already answered whether the publish may happen. A `publish` operation on a collection without a
   workflow fails the dry run and the set is refused.

9. **Protocol surface (identical rules, identical error codes).** REST: `POST
   /items/{c}/{id}/publish`, `POST /items/{c}/{id}/unpublish[?to=archived]`, `PUT|DELETE
   /items/{c}/{id}/schedule`, `POST /items/{c}/publish` and `/unpublish` (bulk). GraphQL: `publish_c`,
   `unpublish_c`, `schedule_c` and the `_many` variants. SOAP: `publish_c`, `unpublish_c`, `schedule_c`
   (WSDL operations exist only for workflow collections). The managed fields are readable and filterable
   everywhere and are not in the GraphQL create/update inputs. All three call one `Enforcer::workflow`.
   The conformance suite (`workflow.*` scenarios) proves they agree.

10. **Flex collections** get publish, unpublish, visibility and the managed attributes through the same
    enforcement point (the mirror to the flex database defines the attributes; items that existed before
    the workflow was enabled read as `published`). **Scheduling is not supported on flex collections**
    (`501 not_supported`): the scheduler claims rows with SQL row locks in the typed store.

## Consequences

- Drafts cannot leak through a forgotten filter, "may edit but not publish" is expressible, and agents
  at `draft`/`edit` level finally have something real to be limited to. The `draft` flag of ADR-012
  stays the author's promise for collections without a workflow.
- Collections that do not opt in are untouched: no columns, no filter, no new routes, same permissions.
  The only global change is the fifth permission action and the new `workflow` registry column.
- The status index and the visibility filter cost an indexed predicate on every read of a workflow
  collection by a non-administrator, and an OR of the principal's editing filters for editors.
- **There is one version of an item.** Editing a published item changes the live item at once; revisions
  let you look at and restore the past, but there is no "pending changes of a published item" layer
  (content versions). That is the biggest limit of this design and a follow-up if it is needed.
- Human approval of a publish exists only as a change set decided by an approver (agents, or a person
  who proposes a set and an administrator who approves it). A writer without `publish` cannot propose a
  publish operation: the plan shows the denial. A "request publication" flow for people is not built.
- Scheduling granularity is the scheduler interval (10 s by default) plus the time a pass takes.
  Publishing cannot be backdated, and an unpublish always lands on `draft`.
- The managed names (`status`, `published_at`, `publish_at`, `unpublish_at`) become unavailable in a
  workflow collection; a collection that already uses them must rename its fields first.
- The admin UI does not know the workflow yet; see [content-workflow.md](../content-workflow.md) for the work it needs.

## Alternatives considered

- **A separate versions table / draft copies of each item** (Directus content versions, WordPress
  revisions as drafts): gives "edit a published item without changing the live one", at the price of a
  second storage shape that every filter, relation, GraphQL type and SOAP type has to know about. Not
  chosen for this step; the single-version model is simple and keeps the Operation IR unchanged.
- **Leave `status` a user field and add only the permission filter helpers:** what users do today; it
  cannot enforce "no publish without the permission", cannot schedule, and the default stays unsafe.
- **A boolean `published`:** cannot say archived, and archived items are the usual "was live, must not
  be deleted" state.
- **Arbitrary configurable states and transitions:** a workflow engine. The status field is a plain
  string, so a future version can add states without a data migration, but we do not build the engine.
- **A scheduler with leader election, a job table or NATS:** more moving parts. `SKIP LOCKED` inside the
  updating transaction gives exactly-once with what every node already has.
- **Check `publish` as a rule on `update`** (allow `status` in an update only for some roles): would make
  publishing a field write, hide it from the activity log's meaning, and need field-level logic in every
  adapter. A separate action is clearer to grant, audit and cap for agents.
