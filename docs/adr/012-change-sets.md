# ADR-012: Change sets: every agent write is planned, decided, applied in one transaction and undoable

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

Phase 3 puts an agent panel in the admin, and Phase 2.5 lays the foundations: an activity log,
agent accounts with an autonomy level, an MCP server, and a way for agents to change content and
schema safely. An agent that writes directly through REST is as dangerous as its worst mistake:
it can drop a field, overwrite many items, or widen a permission, and nobody sees it coming or can
take it back.

What exists already: the schema planner classifies every migration step as `instant`, `rewrite`
or `destructive` and refuses non-instant steps without `confirm`; schema changes run in one
transaction with transactional DDL; item writes go through one enforcement point that builds the
caller's scope and checks written rows inside the write's transaction (ADR-003).

Forces: agents should be useful without a person approving every typo fix; some changes must never
happen without a person; what an agent may do must not depend on who later approves it; a person
must see what will happen before it happens, and be able to take it back.

## Decision

We will route every agent write through a **change set**: a stored list of operations (`schema`,
`item_create`, `item_update`, `item_delete`, `item_restore`, `permission`, `publish`) with this
lifecycle, implemented by the new crate `ochna-changeset` and exposed at `/change-sets`:

1. **Propose.** The operations are stored (`ochna_change_sets`, `ochna_change_ops`, migrations
   owned by the crate with their own checksummed table and advisory lock). Payloads mirror the
   existing REST bodies.
2. **Plan.** A dry run executes every operation for real in a transaction that is always rolled
   back, under the DDL advisory lock, with each operation in a savepoint. Per operation the plan
   reports the planner class (item creates/updates are `instant`, item deletes `destructive`),
   affected rows, the author's permission verdict, the failure if it failed, warnings, whether it
   is reversible, and the planner steps with SQL. Denials and failures are reported, not raised.
3. **Decide.** A pure function `decide(plan, autonomy) -> AutoApply | NeedsApproval | Refused`.
   Denied or failing operations refuse the set. **Fixed rule: destructive steps and permission
   changes always need a person, at every level.** Levels: `suggest` (nothing auto-applies),
   `draft` (only item writes marked `"draft": true`; Ochna has no draft storage yet, so the flag is
   the author's promise, nothing more), `edit` (item creates/updates and `instant` schema steps),
   `publish` (also publish operations). `rewrite` schema steps always need a person. No level
   (people, and every account until agent accounts land) means a person approves. Sets proposed by
   a person never auto-apply; they wait for an explicit approve.
4. **Apply** in ONE transaction: lock the set row, take the DDL advisory lock, compare the schema
   version with the plan's. If it moved, re-plan inside a savepoint; if any operation's class,
   permission verdict or success changed, roll back, store the new plan and return a conflict (the
   set stays `proposed`). Otherwise run every operation: schema operations through
   `SchemaService::apply_in` (the existing planner and DDL on the caller's transaction), item
   operations through the enforcement point (`Enforcer::write_in` via the `ItemGate` trait) with
   the **author's** accountability rebuilt from the database at apply time, never the approver's.
   Item writes after a schema operation are compiled against a snapshot read inside the same
   transaction (`store::load_snapshot_in`), so "create a collection and fill it" is one atomic
   change. Any failure rolls everything back and the set becomes `failed`.
5. **Undo.** At apply time each operation stores its inverse, built from the real before-state:
   create -> delete; update -> the previous values of the touched fields; delete -> restore of
   the whole row (system columns included); create collection -> drop; add field -> drop;
   update field -> the reverse patch; drop field / drop collection -> re-create plus the values
   (up to 1000 rows; beyond that the plan marks the operation irreversible). Undo builds a new
   change set from the inverses in reverse order, plans it, and applies it at once when the
   requester is a person with administrator rights: clicking undo is the approval, including for
   destructive inverse steps (dropping a collection the set created). Otherwise the undo set is
   proposed and waits like any other. Undo of an undo works the same way.

Approval is minimal: administrators approve. Permission and publish operations are typed,
planned and decided (always needing a person), but applying them returns "not supported yet":
Ochna has no publishing, and replacing permissions inside a foreign transaction needs a
transaction-accepting variant in `ochna-auth`.

## Consequences

- An agent's mistake is visible before it lands (classes, row counts, SQL) and reversible after.
  The rule that destructive steps and permission changes need a person is enforced in one pure,
  exhaustively tested function.
- The author's scope applies whoever approves: an administrator approving does not lend the
  administrator's rights, and a permission revoked between propose and approve stops the apply.
- The dry run is exact because it runs the real code against real data, but it costs what the
  change costs: a `rewrite` step really rewrites the table inside the dry run, holding its locks
  until the rollback (bounded by `lock_timeout` 2s and `statement_timeout` 30s). Planning and
  applying serialise with all DDL through the DDL advisory lock.
- `item_restore` writes system columns, which the Operation IR does not allow. It is the one write
  outside the IR: identifiers from the snapshot, values through `ochna-query`'s coercion, bound,
  never interpolated, and only for administrators. This is a deliberate, narrow exception to
  ADR-003.
- Inverses hold before-state, possibly fields the author cannot read; the REST layer shows them
  to administrators only.
- Undo does not detect later edits: undoing a create deletes the item even if someone edited it
  since. Follow-up: store an after-state hash and refuse or warn on drift.
- New internal API in shared crates that siblings may touch: `SchemaService::apply_in`,
  `ochna_schema::service::DDL_LOCK_KEY` (now public), `store::load_snapshot_in`,
  `Enforcer::write_in` and `Enforcer::check_fields`.
- Follow-ups: apply permission operations, an approval rule wider than "administrators" (a person
  with every needed permission), draft storage. (Unifying the level type, taking the level from
  agent accounts and recording change sets in the activity log were done; see the amendment.)

## Amendment: Phase 2.5 integration

- **Date:** 2026-12-07

Once agent accounts (ADR-010), the activity log (ADR-009) and the MCP server (ADR-011) were merged with change sets, the
open follow-ups were closed as follows.

1. **One autonomy type.** `ochna_changeset::Level` is gone; the crate uses and re-exports `ochna_auth::AutonomyLevel`
   (same strings, same order). The level is never taken from a request: the REST layer and MCP take it from the
   caller's `Accountability::autonomy`, which only agent tokens set. `AppState`'s autonomy resolver was removed.
2. **Agents are authors.** A set proposed with an `ochna_agt_` token is stored with `author_kind = 'agent'`,
   `author_id` = the agent, `on_behalf_of` = its owner (whatever the request body says) and the agent's level. At plan
   and apply time the author's accountability is rebuilt with `AuthService::agent_accountability(agent_id)`, the same
   resolution as the agent token (owner's role intersected with the cap role, admin only when both roles are admin
   roles). A paused agent or an inactive owner is refused: a pending set of a paused agent fails on approve instead of
   running with the owner's full rights. Auto-applied sets (an agent within its level) apply right away. API tokens
   still count as automation without a level (they never auto-apply); callers over MCP without an agent token count as
   people.
3. **Agents never approve.** `approve` needs a human administrator (an agent whose owner and cap role are both admin
   roles is refused, as for identity management). Rejecting and undoing stay open to the author; for an agent's set,
   the owner counts as an author too (they can see, reject and undo it), and lists show a user their agents' sets.
4. **Who applies schema operations (rule decision).** Schema operations need administrator rights. An author that has
   them (a person or an agent whose owner and cap role are admin roles) proposes and, within its level, auto-applies
   them as before. An **agent without administrator rights may propose schema operations**; their plan verdict is
   `allowed` with `needs_approver: true`, which the fixed rule treats like a destructive step: a person must approve,
   at every level. On approval by a **human administrator**, those schema operations run with the approver's
   administrator rights; every item operation of the same set still runs with the author's own scope, and the approver
   is recorded. Without such an approver (auto-apply, or an approver that is not a human administrator) the apply is
   refused. People and API tokens without administrator rights are still refused schema operations. Rationale: schema
   operations have no per-collection scope to intersect, the approving administrator could make the same change
   directly, and they see the exact planned steps before approving; item writes, where scopes do differ, keep the
   "author's scope, never the approver's" rule.
5. **Activity log.** Item writes of a set are recorded by the enforcement point with the set's `change_set_id`; schema
   operations applied by a set are recorded as `schema.apply` (with a `$schema` revision) through the same hook as
   `/schema` routes, on the set's transaction, with the author as actor. Lifecycle steps are recorded as
   `change_set.propose`, `change_set.approve` (actor: the approver), `change_set.reject`, `change_set.apply` (actor:
   the author; summary says `auto` and `approved_by`) and `change_set.undo` (on the original set, naming the undo set),
   keyed under the pseudo collection `$change_sets`. The seam is `ItemGate::schema_applied` / `ItemGate::event`
   (default no-ops) so `ochna-changeset` does not depend on `ochna-audit`.
6. **MCP.** `propose_changes`, `get_change_set`, `list_change_sets` (ADR-011 update).
7. **Annotations.** `update_field` patches take `description` / `agent_hint` (`null` clears), `create_collection`
   takes them for the collection, and a new `update_collection` action changes collection annotations (metadata only,
   `instant`; flex settings stay out of change sets). Inverses restore the previous annotations.

## Alternatives considered

- **Let agents call REST directly with narrow roles.** Simple, but nothing is previewed or
  reversible, and roles cannot express "instant steps yes, destructive steps no". Rejected.
- **Plan without executing (planner dry run only).** Cheap, but cannot count affected rows, cannot
  see failures that depend on data (NOT NULL over existing NULLs, unique conflicts), and cannot
  plan an operation that depends on an earlier one in the same set (fill a new collection).
  Rejected in favour of an exact, rolled-back trial run.
- **Approver's permissions at apply time.** Lets an agent launder a change through an admin's
  click. Rejected: the author's scope always applies.
- **Implement the scope building inside `ochna-changeset`.** Would create a second enforcement
  point. Rejected: the crate reaches the server's `Enforcer` through the `ItemGate` trait.
- **Undo by restoring a database snapshot / point-in-time recovery.** Takes everybody else's
  changes back too. Rejected; per-operation inverses only touch what the set touched.
