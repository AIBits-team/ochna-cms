# Change sets

Agents never write directly. Every write an agent (or a person, if they choose) wants to make is
submitted as a **change set**: a list of operations that Ochna plans with a dry run, decides on,
applies in one transaction and can undo. Design: [ADR-012](adr/012-change-sets.md). Code:
`crates/ochna-changeset`, routes in `crates/ochna-server/src/routes/change_sets.rs`.

```text
propose -> plan (dry run) -> decide -> approve -> apply (one transaction) -> undo (a new change set)
                                 \-> reject
```

## Lifecycle in short

1. `POST /change-sets` stores the operations, runs a **dry run** with the caller's permissions
   (everything executes for real in a transaction that is rolled back) and returns the plan and the
   decision.
2. The **decision** is `auto_apply`, `needs_approval` or `refused` (see [Decisions](#decisions)).
   A refused set is stored as `rejected`. Sets proposed by a person are never applied on their own:
   they wait for `approve`.
3. `POST /change-sets/{id}/approve` (administrators) applies the set in ONE transaction with the
   **author's** permissions, not the approver's. If the schema changed since the plan, the set is
   re-planned first; if the plan is different now, nothing is applied, the set stays `proposed` with
   the new plan and the answer is `409 change_set_conflict`.
4. `POST /change-sets/{id}/undo` builds a new change set from the inverses captured at apply time and
   applies it at once for an administrator (clicking undo is the approval, also for destructive
   inverse steps), or leaves it proposed for anyone else.

Statuses: `proposed`, `applied`, `rejected`, `failed` (apply failed and was rolled back), `undone`
(its undo set was applied). `approved` and `superseded` are reserved and not used yet.

## Endpoints

All need authentication (`Authorization: Bearer <JWT or ochna_pat_...>`).

| Method and path | Who | What |
| --------------- | --- | ---- |
| `POST /change-sets` | any authenticated caller | propose; returns `201 {data: {change_set, plan, decision, applied}}` |
| `GET /change-sets?status=&limit=&offset=` | administrators see all, others their own | newest first, `limit` 1..200 (default 50) |
| `GET /change-sets/{id}` | administrators, the author | one set with operations, last plan and decision |
| `POST /change-sets/{id}/plan` | administrators, the author | re-plan a proposed set now |
| `POST /change-sets/{id}/approve` | administrators | apply; `200` with the applied set |
| `POST /change-sets/{id}/reject` | administrators, the author | body optional: `{"note": "..."}` |
| `POST /change-sets/{id}/undo` | administrators, the author | `201` with the undo set (applied for an administrator) |

Errors use the usual envelope. Specific codes: `change_set_conflict` (409, `details.plan` is the new
plan), `apply_failed` (422, everything was rolled back, the set is `failed`; `details.seq` is the
failing operation, `details.cause` the underlying code such as `forbidden`, `conflict`,
`field_not_allowed`), `invalid_state` (409, for example approving a set that is not proposed),
`not_supported` (501, permission and publish operations cannot be applied yet).

Inverses hold the before-state of rows, possibly fields the author cannot read, so only
administrators see them; for others `inverse` is `null` and `inverse_redacted` is `true`.

## Operations

Each operation is a JSON object with a `kind`. The payloads mirror the REST bodies.

### Schema (`"kind": "schema"`)

Administrators only. The `action` selects the endpoint whose body it mirrors.

```json
{"kind": "schema", "action": "create_collection", "name": "article",
 "fields": [{"name": "title", "type": "string", "nullable": false},
            {"name": "slug", "type": "string", "unique": true}]}
{"kind": "schema", "action": "add_field", "collection": "article",
 "field": {"name": "views", "type": "integer", "nullable": false, "default": 0}}
{"kind": "schema", "action": "update_field", "collection": "article", "field": "title",
 "patch": {"name": "headline", "type": "text", "nullable": true, "unique": false, "default": null}}
{"kind": "schema", "action": "drop_field", "collection": "article", "field": "views"}
{"kind": "schema", "action": "drop_collection", "collection": "article"}
```

`create_collection` is `POST /schema/collections`, `add_field` is `POST .../fields` (the field goes
under `field`), `update_field` is `PATCH .../fields/{field}` (the body goes under `patch`;
`"default": null` clears the default, a missing key leaves it), the drops are the `DELETE`s. No
`confirm` flag: the change set's decision is the confirmation.

### Items

```json
{"kind": "item_create", "collection": "article", "data": {"title": "Hello"}, "draft": true}
{"kind": "item_update", "collection": "article", "key": "6f1c...", "data": {"title": "Hello again"}}
{"kind": "item_delete", "collection": "article", "key": "6f1c..."}
```

`key` is the item id. `data` is what `POST/PATCH /items/{collection}` take (one item). `draft` is
only meaningful for creates and updates (see the `draft` level). `id`, `created_at` and
`updated_at` cannot be set.

`item_restore` re-inserts a whole row including its system columns. It is what undoing a delete
produces, and only administrators may use it:

```json
{"kind": "item_restore", "collection": "article",
 "data": {"id": "6f1c...", "created_at": "2026-12-01T10:00:00Z", "updated_at": "2026-12-02T09:00:00Z", "title": "Hello"}}
```

### Permissions and publishing

```json
{"kind": "permission", "role": "1b7e...", "permissions": [{"collection": "article", "action": "read", "fields": ["title"]}]}
{"kind": "publish", "collection": "article", "key": "6f1c...", "unpublish": false}
```

`permission` mirrors `PUT /roles/{id}/permissions` (`"role": null` is the Public role). Both are
planned and decided (a permission change always needs a person), but **applying them is not
supported yet**: approving returns `501 not_supported` and the set becomes `failed`. Ochna has no
publishing yet, and permission changes need a transactional variant in `ochna-auth`.

## The plan

```json
{
  "base_schema_version": 7,
  "risk": "destructive",
  "valid": true,
  "permitted": true,
  "requires_human": true,
  "reasons": ["operation 2 is destructive (delete item 6f1c... of 'article'): destructive steps always need a person"],
  "planned_at": "2026-12-07T16:00:00Z",
  "ops": [
    {"seq": 0, "kind": "schema", "summary": "add field 'summary' (text) to 'article'",
     "class": "instant", "affected_rows": 2, "permission": {"allowed": true}, "reversible": true,
     "steps": [{"kind": "add_column", "class": "instant",
                "description": "add column c_article.summary (text)",
                "sql": ["ALTER TABLE \"c_article\" ADD COLUMN \"summary\" text"]}]},
    {"seq": 1, "kind": "item_update", "summary": "update item 0a3d... of 'article': summary",
     "class": "instant", "affected_rows": 1, "permission": {"allowed": true}, "reversible": true},
    {"seq": 2, "kind": "item_delete", "summary": "delete item 6f1c... of 'article'",
     "class": "destructive", "affected_rows": 1, "permission": {"allowed": true}, "reversible": true}
  ]
}
```

Per operation: `class` (the planner's class for schema operations; item creates, updates and
restores are `instant`, deletes `destructive`), `affected_rows` (rows written by an item operation;
rows of the table for a schema operation, 0 for a new collection), `permission` (the author's
verdict with a `reason` when denied), `error` (why it failed in the dry run), `warnings`,
`reversible` and the planner `steps` with SQL. `requires_human` is the fixed rule.

The dry run runs the real code against real data, so failures that depend on data (a NOT NULL over
existing NULLs, a unique conflict, an item outside the author's rows) show up here. It also costs
what the change costs: a `rewrite` step rewrites the table inside the dry run (then rolls back).

## Decisions

`decide(plan, level)` is a pure function (`ochna_changeset::decide`):

1. any denied or failing operation: `refused`;
2. **fixed rule**: a `destructive` step or a `permission` operation: `needs_approval`, at every level;
3. no level, or `suggest`: `needs_approval`;
4. `draft`: `auto_apply` only if every operation is an item create/update marked `"draft": true`;
5. `edit`: `auto_apply` if every operation is an item create/update/restore or an `instant` schema step;
6. `publish`: like `edit`, publish operations included.

`rewrite` schema steps always need a person. Ochna has no draft storage yet: a `draft` write is a
normal write that the author promises is a draft, so treat `draft` as a narrower `edit`.

The level belongs to the author's account and is never taken from the request. Agent accounts (which
carry the level) are built separately; until they are merged nobody has a level and every change set
waits for a person. Only automated authors (API tokens today, agent accounts later) auto-apply; a
set proposed by a person is applied only by an explicit approve, even when the decision is
`auto_apply`.

## Undo

Inverses are captured at apply time from the real before-state:

| Operation | Inverse |
| --------- | ------- |
| `item_create` | `item_delete` of the new id |
| `item_update` | `item_update` with the previous values of the touched fields |
| `item_delete` | `item_restore` of the whole row (same id and timestamps) |
| `item_restore` | `item_delete` |
| `create_collection` | `drop_collection` |
| `add_field` | `drop_field` |
| `update_field` | `update_field` with the reverse patch (a type change back can fail or lose precision) |
| `drop_field` | `add_field` (nullable, no default), the non-null values back, then NOT NULL / default |
| `drop_collection` | `create_collection` plus an `item_restore` per row |

Drops keep at most 1000 rows; beyond that the operation is marked irreversible in the plan and undo
is refused. Undo is a new change set whose `undo_of` points at the original; when it is applied the
original becomes `undone`. Undoing an undo re-applies the original change. Undo does not notice
later edits by others: undoing a create deletes the item even if it changed since.

## Example: an agent adds a field and fills it

```http
POST /change-sets
Authorization: Bearer ochna_pat_...

{"title": "Add reading time", "reason": "requested in the editorial channel",
 "ops": [
   {"kind": "schema", "action": "add_field", "collection": "article",
    "field": {"name": "reading_minutes", "type": "integer"}},
   {"kind": "item_update", "collection": "article", "key": "0a3d...", "data": {"reading_minutes": 4}}
 ]}
```

```json
{"data": {
  "change_set": {"id": "c41f...", "status": "proposed", "risk": "instant", "author": {"kind": "api_token", "id": "..."}, "...": "..."},
  "plan": {"risk": "instant", "valid": true, "permitted": true, "requires_human": false, "ops": ["..."]},
  "decision": {"outcome": "needs_approval", "reasons": ["the author has no autonomy level: a person approves"]},
  "applied": false
}}
```

Schema operations need an administrator author, so this works for an agent whose account has an
administrator role. An administrator then reviews and approves:

```http
POST /change-sets/c41f.../approve
```

and can take it back with `POST /change-sets/c41f.../undo` (drops the field again).

## Rust API

```rust
use ochna_changeset::{Author, ChangeSetService, Proposal, decide, Level};

let svc = ChangeSetService::new(schema_service, auth_service, Arc::new(enforcer));
svc.migrate().await?;
let p = svc.propose(Proposal { title, reason, ops }, Author::api_token(user_id, Some(Level::Edit))).await?;
// p.plan, p.decision, p.applied
svc.approve(id, &admin_accountability).await?;
svc.reject(id, &who, Some("not now".into())).await?;
svc.undo(id, &who, Author::user(who.user_id)).await?;
```

`ochna-server` builds the service in `AppState` with its `Enforcer` as the `ItemGate`, and runs the
crate's migrations at start-up.
