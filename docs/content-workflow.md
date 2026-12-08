# Content workflow: draft, publish, schedule

Design: [ADR-013](adr/013-content-workflow.md). A collection can opt in to a `draft_publish` workflow. Its items
then have a `status`, are invisible to the public until published, and can be published and unpublished on a date.
Collections that do not opt in are not affected in any way.

## Turn it on

When creating a collection, or later on an existing one:

```sh
curl -X POST localhost:8080/schema/collections -H "authorization: Bearer $ADMIN" -H 'content-type: application/json' \
  -d '{"name":"post","workflow":"draft_publish","fields":[{"name":"title","type":"string","nullable":false}]}'

# an existing collection: its items stay visible (they become `published`)
curl -X PATCH localhost:8080/schema/collections/article -H "authorization: Bearer $ADMIN" -H 'content-type: application/json' \
  -d '{"workflow":"draft_publish","confirm":true}'
```

Enabling it on a collection with items builds an index over the table, which the planner classifies as `rewrite`,
so `confirm` is required (the same rule as every other non-instant schema change; a change set asks the same).
Turning it off (`"workflow":"none"`) drops the four columns and is `destructive`. It fails if the collection already
has a field called `status`, `published_at`, `publish_at` or `unpublish_at`: rename or drop that field first.

## The managed fields

| Field | Type | Meaning |
| ----- | ---- | ------- |
| `status` | string, not null | `draft` (new items), `published` or `archived` |
| `published_at` | timestamp | when the item last became published |
| `publish_at` | timestamp | when it is scheduled to be published; cleared when that happens (or on a manual publish) |
| `unpublish_at` | timestamp | when it is scheduled to go back to draft; cleared when that happens |

They are ordinary readable, filterable and sortable fields in REST, GraphQL and SOAP, and show up in the OpenAPI
document as read-only. They cannot be written with `create` or `update` (`400 invalid_value`; in GraphQL they are not in
the input types, so a query that names them is `invalid_request`): only the operations below write them. A new item is
always a draft.

## Who sees what

For a collection with the workflow, a read returns an item when the caller may read the collection **and**

* the item is `published`, or
* the caller is an administrator, or
* the caller holds `create`, `update` or `publish` on the collection and the item is inside the row filter of that
  permission (a permission without a filter shows every draft; one with `{"owner": "$CURRENT_USER"}` shows the
  caller's own drafts).

So the Public role and a read-only role see only published items, whatever `read` filter they have. A draft the caller
cannot see is `null` / `404 not_found` on `get`, exactly like an item outside the row filter. The rule is applied once in
the enforcement point, so REST, GraphQL and SOAP return the same rows. Writes keep their own permission's row filter:
a role that may `update` or `delete` an item reaches it whatever its status.

## The `publish` permission

`publish` is a fifth permission action next to `create`, `read`, `update` and `delete`:

```sh
curl -X PUT localhost:8080/roles/$ROLE/permissions -H "authorization: Bearer $ADMIN" -H 'content-type: application/json' -d '[
  {"collection":"post","action":"read"},
  {"collection":"post","action":"update"},
  {"collection":"post","action":"publish","filter":{"owner":{"_eq":"$CURRENT_USER"}}}
]'
```

Publishing, unpublishing and scheduling need it, whatever the caller may `update`. Its `filter` limits which items
can be published: an item outside it is `not_found`. Without it the answer is `403 forbidden` (anonymous: `401
unauthenticated`). A permission on a collection without a workflow is accepted but has no effect.

## Operations

| | REST | GraphQL | SOAP |
| - | ---- | ------- | ---- |
| publish | `POST /items/{c}/{id}/publish` | `publish_c(id)` | `publish_c` |
| unpublish | `POST /items/{c}/{id}/unpublish[?to=archived]` | `unpublish_c(id, archive)` | `unpublish_c` (`id`, `archive`?) |
| schedule | `PUT /items/{c}/{id}/schedule` `{"publish_at": ..., "unpublish_at": ...}` | `schedule_c(id, publish_at, unpublish_at)` | `schedule_c` (`id`, `publishAt`?, `unpublishAt`?) |
| clear the schedule | `DELETE /items/{c}/{id}/schedule` | `schedule_c(id, publish_at: null, unpublish_at: null)` | `schedule_c` with both dates `xsi:nil` |
| publish many | `POST /items/{c}/publish` `{"keys": [...]}` or `{"filter": {...}}` | `publish_c_many(keys \| filter)` | not offered (use single items) |
| unpublish many | `POST /items/{c}/unpublish[?to=archived]` | `unpublish_c_many(keys \| filter, archive)` | not offered |

All of them answer the item as the caller may read it (bulk: the items that changed). They exist only for collections
that opted in; for another collection REST answers `422 workflow_not_enabled`, GraphQL has no such field and the
SOAP WSDL has no such operation.

* **Publish** sets `status` to `published` and `published_at` to now and clears a pending `publish_at`. **Unpublish**
  takes a published item to `draft` (or `archived`) and clears a pending `unpublish_at`. Both are idempotent: the item
  is returned as it is and nothing is logged when it is already there. An archived item can be published again.
* **Schedule** takes `publish_at` and/or `unpublish_at` (RFC 3339). A date left out stays as it is, `null` clears
  it. Dates must lie in the future (`400 invalid_value`) and `unpublish_at` must be after `publish_at`. A published
  item cannot get a `publish_at` (`409 invalid_state`); unpublish it first, or schedule only its `unpublish_at`.
* Bulk calls take exactly one of `keys` (at most 1000) or `filter`, like the other bulk routes; an empty `keys` list is
  a no-op that still needs the permission.
* GraphQL root fields run one after the other, each in its own transaction (a bulk mutation is all-or-nothing).

## Scheduling

Every node runs a scheduler task. On each pass it publishes the drafts whose `publish_at` has passed and returns the
published items whose `unpublish_at` has passed to draft, in transactions of at most `OCHNA_SCHEDULER_BATCH` items:

```sql
SELECT id FROM c_post WHERE status = 'draft' AND publish_at <= $now
ORDER BY publish_at, id LIMIT $batch FOR UPDATE SKIP LOCKED
```

The select runs **in the transaction that updates the rows**. Two nodes passing at the same moment never claim the
same item: the second skips a row the first holds locked, and a row that was already updated no longer matches. An item
is therefore published exactly once without a leader, a job table or any other coordination (tested with two nodes
racing). The activity entry and revision of the change (actor `system`) commit with it. If every node was down at the
due time the item is published at the next pass, late and not lost; a failed pass is logged and retried. The time is a
parameter of the pass (`Enforcer::run_scheduled(as_of, batch)`), which is how the integration tests and the
conformance suite run scheduled publication on a controlled clock.

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_SCHEDULER_INTERVAL_SECS` | `10` | Seconds between passes on this node. `0` turns the scheduler off on this node (scheduled items then wait for a node that has it on). This is also the scheduling granularity. |
| `OCHNA_SCHEDULER_BATCH` | `100` | Most items one transaction claims (1 to 1000); a pass repeats until nothing is due. |

## Revisions and the activity log

Every transition is written in the same transaction as the change ([ADR-009](adr/009-revisions-and-activity-log.md)):
activity actions `item.publish`, `item.unpublish` and `item.schedule` (the scheduler's own are `item.publish` /
`item.unpublish` by the actor `system`), and a revision whose delta shows the status and date changes, so
`GET /items/{c}/{id}/revisions` is the publication history. A no-op transition (already published) writes nothing.

## Agents and change sets

* A **direct** publish, unpublish or schedule by an agent needs autonomy level `publish`; below it the answer is
  `403 autonomy_too_low` (the agent's owner and cap role must also grant the `publish` permission, as for any action).
* A **change set** with a `{"kind": "publish", "collection": "post", "key": "...", "unpublish": false}` operation
  applies now ([ADR-012](adr/012-change-sets.md) left this as a follow-up). Level `publish` auto-applies it, lower levels
  wait for an administrator's approval, and it runs with the author's permissions (the author needs `publish`).
  The inverse is the opposite step, so `undo` works. On a collection without a workflow the dry run fails and the set is
  refused. A change set can also create a collection with the workflow or turn it on (`workflow` in the schema operation).
* A person without the `publish` permission cannot propose a publish operation (the plan shows the denial), so there
  is no "request publication" flow for people yet.

## Flex collections

Flex collections support the workflow: the managed attributes are mirrored to the flex database, publish and unpublish
work, visibility is the same, and items that existed when the workflow was enabled read as `published`.
**Scheduling is not supported on them** (`501 not_supported`; the scheduler uses SQL row locks in the typed store), and
change sets cannot write flex collections at all yet.

## Errors

| Code | Status | When |
| ---- | ------ | ---- |
| `forbidden` / `unauthenticated` | 403 / 401 | no `publish` permission |
| `autonomy_too_low` | 403 | an agent below level `publish` called an operation directly |
| `not_found` | 404 | the item is missing, invisible, or outside the `publish` permission's filter |
| `workflow_not_enabled` | 422 | the collection did not opt in |
| `invalid_value` | 400 | a managed field in `create`/`update`; a past or malformed date; `unpublish_at` not after `publish_at`; `to` not `draft`/`archived` |
| `invalid_state` | 409 | a `publish_at` for an item that is already published |
| `invalid_operation` | 400 | a bulk call without exactly one of `keys` / `filter`; a schedule with no date at all |
| `not_supported` | 501 | scheduling a flex collection |

GraphQL uses the same codes in `extensions.code`. SOAP faults carry the same code and HTTP status.

## What is not built

* **No second version of a published item.** Editing a published item changes what the public sees at once; revisions
  show and restore the past but there is no "pending changes" layer. Draft copies / content versions are a follow-up.
* No approval flow for people (request publication, approver decides); change sets give it to agents.
* No custom states or transitions; no scheduled `archive` (a scheduled unpublish returns to `draft`).
* No scheduling on flex collections; no bulk schedule; SOAP has no bulk publish.
* No per-locale or per-channel publication (that is the omni-publishing stream).
* Disabling the workflow deletes the status history of the items (the revisions keep it).

## Admin UI work this needs

The admin (`admin/`) is owned by another stream and was not changed. It needs, in this order:

1. **Permission matrix**: a `publish` column (the action list is now `create, read, update, delete, publish`); show it
   only for workflow collections.
2. **Collection builder**: a "Draft / publish workflow" switch on create and in settings (`workflow` on the schema
   endpoints; show the `confirm` dialog for the rewrite, and the destructive one for turning it off); hide the four
   managed fields from the field editor (they are read-only and cannot be edited or dropped).
3. **Content list**: a `status` column and filter (draft / published / archived / scheduled), default view that shows
   drafts to those who may see them.
4. **Item editor**: a status badge, Publish / Unpublish / Archive buttons shown to callers with `publish`, a
   "Schedule" date picker (`publish_at`, `unpublish_at`) and the managed fields excluded from the create/update body.
   The revisions panel will show `item.publish` / `item.unpublish` / `item.schedule` entries.
5. **Change sets screen**: render `publish` operations (they now apply) and the `workflow` of schema operations.
6. **Mock mode**: mirror the endpoints above in the in-memory mock.
