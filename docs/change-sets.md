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
   A refused set is stored as `rejected`. A set from an agent whose decision is `auto_apply` is applied
   right away. Sets proposed by a person are never applied on their own: they wait for `approve`.
3. `POST /change-sets/{id}/approve` (human administrators and designated approvers, see
   [Who may approve](#who-may-approve); agents never approve) applies the set in ONE
   transaction with the **author's** permissions, not the approver's (one exception: schema operations
   proposed by an agent without administrator rights, see [Who applies schema operations](#who-applies-schema-operations)). If the schema changed since the plan, the set is
   re-planned first; if the plan is different now, nothing is applied, the set stays `proposed` with
   the new plan and the answer is `409 change_set_conflict`.
4. `POST /change-sets/{id}/undo` builds a new change set from the inverses captured at apply time and
   applies it at once for an administrator (clicking undo is the approval, also for destructive
   inverse steps), or leaves it proposed for anyone else.

Statuses: `proposed`, `applied`, `rejected`, `failed` (apply failed and was rolled back), `undone`
(its undo set was applied). `approved` and `superseded` are reserved and not used yet.

## Endpoints

All need authentication (`Authorization: Bearer <JWT, ochna_pat_... or ochna_agt_...>`). "The author" is the
user who proposed the set, or for an agent's set the agent itself and the owner it acts for. Agents can also
use the MCP tools `propose_changes`, `get_change_set` and `list_change_sets` ([mcp.md](mcp.md)).

| Method and path | Who | What |
| --------------- | --- | ---- |
| `POST /change-sets` | any authenticated caller | propose; returns `201 {data: {change_set, plan, decision, applied}}` |
| `GET /change-sets?status=&limit=&offset=` | administrators and designated approvers see all, others their own (a user also sees their agents' sets) | newest first, `limit` 1..200 (default 50); every set carries `abilities` |
| `GET /change-sets/{id}` | administrators, designated approvers, the author | one set with operations, last plan, decision and `abilities` |
| `GET /change-sets/{id}/activity` | whoever may see the set | its activity trail (see [Activity log](#activity-log)), oldest first |
| `POST /change-sets/{id}/plan` | whoever may see the set | re-plan a proposed set now |
| `POST /change-sets/{id}/approve` | human administrators, designated approvers | apply; `200` with the applied set |
| `POST /change-sets/{id}/reject` | administrators, designated approvers, the author | body optional: `{"note": "..."}` |
| `POST /change-sets/{id}/undo` | administrators, designated approvers, the author | `201` with the undo set (applied at once for a person whose approval ability covers it) |

`abilities` is what the caller may do with the set right now, so a UI need not repeat the rules:
`{"approve": {"allowed": false, "code": "separation_of_duties", "reason": "..."}, "reject": {...}, "undo": {...},
"undo_applies_now": true}`. Codes: `forbidden`, `approval_level_too_low`, `separation_of_duties`, `invalid_state`,
`not_reversible`.

Errors use the usual envelope. Specific codes: `approval_level_too_low` and `separation_of_duties` (403, see
[Who may approve](#who-may-approve)), `agent_budget_exceeded` (429, an agent's daily proposal budget, see
[mcp.md](mcp.md#agent-budgets)), `change_set_conflict` (409, `details.plan` is the new
plan), `apply_failed` (422, everything was rolled back, the set is `failed`; `details.seq` is the
failing operation, `details.cause` the underlying code such as `forbidden`, `conflict`,
`field_not_allowed`), `invalid_state` (409, for example approving a set that is not proposed),
`not_supported` (501, permission operations cannot be applied yet).

Inverses hold the before-state of rows, possibly fields the author cannot read, so only
administrators see them; for others `inverse` is `null` and `inverse_redacted` is `true`.

## Operations

Each operation is a JSON object with a `kind`. The payloads mirror the REST bodies.

### Schema (`"kind": "schema"`)

Administrators, and agents (see [Who applies schema operations](#who-applies-schema-operations)). The
`action` selects the endpoint whose body it mirrors.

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
{"kind": "schema", "action": "update_collection", "collection": "article",
 "patch": {"description": "News articles", "agent_hint": null}}
```

Annotations: `create_collection` takes an optional `description` and `agent_hint` for the collection;
`update_field` patches take `description` and `agent_hint` (`null` clears, a missing key leaves it);
`update_collection` changes the collection's annotations only (metadata, `instant`, no SQL; flex settings
cannot be changed by a change set).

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

`permission` mirrors `PUT /roles/{id}/permissions` (`"role": null` is the Public role). A permission change is
planned and decided (it always needs a person), but **applying it is not supported yet**: approving returns `501
not_supported` and the set becomes `failed`; it needs a transactional variant in `ochna-auth`.

`publish` applies on a collection with a [content workflow](content-workflow.md) ([ADR-013](adr/013-content-workflow.md)):
it publishes the item (`"unpublish": true` takes it back to `draft`), with the author's `publish` permission, in the set's
transaction; its inverse is the opposite step. On a collection without a workflow the dry run fails and the set is
refused. A `schema` operation can create a collection with, or switch on, `"workflow": "draft_publish"`.

Since [ADR-017](adr/017-content-versions.md) an `item_update` of a *published* item in a typed workflow collection saves a
pending draft version (activity `item.draft`, tagged with the change set), and a `publish` operation of an already
published item applies that version. That publish is **irreversible**: the plan says so, `undo` does not restore the
previous published content (it is in the item's revisions).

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

`rewrite` schema steps always need a person. Except for published items of a typed workflow
collection (where an update is a real pending version, ADR-017), Ochna has no draft storage: a `draft` write is a
normal write that the author promises is a draft, so treat `draft` as a narrower `edit`.

The level belongs to the author's account and is never taken from the request: it is the agent
account's `autonomy_level` (`ochna_auth::AutonomyLevel`, ADR-010), read from the agent token. Only
agents have one, so only agents' sets auto-apply. API tokens are automation without a level (their
sets wait); a set proposed by a person is applied only by an explicit approve, even when the decision
is `auto_apply`.

At plan and apply time an agent author's permissions are rebuilt from its account
(`AuthService::agent_accountability`: owner's role intersected with the cap role). A paused agent or an
inactive owner is refused, so approving a paused agent's pending set fails (`403`, the set becomes
`failed`) instead of running with the owner's rights.

### Who may approve

([ADR-015](adr/015-change-set-approvers-and-agent-budgets.md).) A role has `approve_change_sets`: `none` (default),
`instant`, `rewrite` or `destructive`, the highest risk class its holders may approve (`rewrite` covers `instant`, and so
on). Set it with `POST/PATCH /roles`; `GET /users/me` reports the caller's effective value. Then:

- a human **administrator** approves anything, permission changes included;
- a **designated approver** approves sets whose risk class their ability covers, never permission changes, and never a
  set they proposed or one of their own agents proposed (`separation_of_duties`); an undo set is exempt;
- an **agent** never approves; the fixed rule (destructive steps and permission changes need a person) is unchanged;
- designated approvers and administrators see every change set; they may also reject and undo.

Undoing a set that added a field drops the field, which is `destructive`: it is applied at once only by an administrator
or a `destructive` approver, otherwise the undo set waits. Undoing a deleted item (`item_restore`) stays administrators
only.

### Who applies schema operations

Schema operations need administrator rights. An agent whose owner and cap role are both administrator
roles has them: it proposes schema operations like an administrator and, at `edit` or `publish`,
`instant` steps auto-apply. An agent **without** administrator rights may still propose schema
operations: the plan marks them `"permission": {"allowed": true, "needs_approver": true}` and the set
always needs a person. When a human administrator approves, those schema operations run with the
approver's rights; item operations in the same set still run with the agent's own scope. People and
API tokens without administrator rights cannot propose schema operations (refused). See the ADR-012
amendment for the reasoning.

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
Authorization: Bearer ochna_agt_...

{"title": "Add reading time", "reason": "requested in the editorial channel",
 "ops": [
   {"kind": "schema", "action": "add_field", "collection": "article",
    "field": {"name": "reading_minutes", "type": "integer"}},
   {"kind": "item_update", "collection": "article", "key": "0a3d...", "data": {"reading_minutes": 4}}
 ]}
```

```json
{"data": {
  "change_set": {"id": "c41f...", "status": "proposed", "risk": "instant",
                 "author": {"kind": "agent", "id": "<agent>", "on_behalf_of": "<owner>", "autonomy": "draft"}, "...": "..."},
  "plan": {"risk": "instant", "valid": true, "permitted": true, "requires_human": false, "ops": ["..."]},
  "decision": {"outcome": "needs_approval", "reasons": ["operation 0 (add field 'reading_minutes' (integer) to 'article'): autonomy level 'draft' covers only item writes marked \"draft\""]},
  "applied": false
}}
```

At `edit` the same set would have been applied at once (an instant schema step and an item update, for
an agent with administrator rights). At `draft` an administrator reviews and approves:

```http
POST /change-sets/c41f.../approve
```

and can take it back with `POST /change-sets/c41f.../undo` (drops the field again).

## Activity log

Everything a change set does is in the activity log ([ADR-009](adr/009-revisions-and-activity-log.md)) with
its id, so `GET /activity?change_set=<id>` shows the whole story:

| Action | Actor | When |
| ------ | ----- | ---- |
| `change_set.propose` | the author | stored and planned (summary: status, risk, decision, `undo_of`) |
| `change_set.approve` | the approving person | approved (right before the apply) |
| `change_set.apply` | the author | applied (summary: `auto`, `approved_by`) |
| `change_set.reject` | who rejected it | rejected (summary: `note`) |
| `change_set.undo` | who asked | an undo set was created for this set (summary: `undo_set`) |
| `agent.budget_exceeded` | the agent | an agent's daily budget refused a request (not tied to a set; item `$agents/<id>`) |
| `item.create` / `item.update` / `item.delete` | the author | each item write, with its revision |
| `schema.apply` | the author | each schema operation, with a `$schema` revision of the collection |

Lifecycle entries are keyed under the pseudo collection `$change_sets` (item = the set id). An agent
actor has `kind: "agent"` and `on_behalf_of` = its owner. Everything is written in the transaction that
makes the step happen, so a rolled-back apply leaves no entries.

## Rust API

```rust
use ochna_changeset::{Author, AutonomyLevel, ChangeSetService, Proposal, decide};

let svc = ChangeSetService::new(schema_service, auth_service, Arc::new(enforcer));
svc.migrate().await?;
let p = svc.propose(Proposal { title, reason, ops }, Author::api_token(user_id, Some(AutonomyLevel::Edit))).await?;
// p.plan, p.decision, p.applied
svc.approve(id, &admin_accountability).await?;
svc.reject(id, &who, Some("not now".into())).await?;
svc.undo(id, &who, Author::user(who.user_id)).await?;
```

`ochna-server` builds the service in `AppState` with its `Enforcer` as the `ItemGate` (which also records
schema changes and lifecycle steps in the activity log through `ItemGate::schema_applied` / `ItemGate::event`),
and runs the crate's migrations at start-up. An agent author is `Author { kind: AuthorKind::Agent, id: agent_id,
on_behalf_of: Some(owner_id), autonomy: Some(level) }`.
