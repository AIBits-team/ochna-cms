# ADR-015: Change set approvers who are not administrators, and enforced agent budgets

- **Status:** Proposed
- **Date:** 2026-12-08
- **Deciders:** Ochna maintainers

## Context

Phase 3's exit gate has a person with an Editor role and no administrator rights asking an agent for a new field, and
"a designated approver (not necessarily an administrator)" approving it in the review screen. ADR-012 left two follow-ups
open: only administrators may approve, and agent budgets (ADR-010) are stored but not enforced.

Constraints that stay: destructive steps and permission changes always need a person (the fixed rule of ADR-012); the
author's scope always governs item writes, whoever approves; an agent never approves; permissions are decided in one place.

## Decision

### Approvers

A role gets one new setting, `approve_change_sets`: `none` (default), `instant`, `rewrite` or `destructive`, the highest
risk class of change set (the planner's classes, `OpClass`) its holders may approve. It is set on `POST/PATCH /roles`,
stored in `ochna_roles` (auth migration `0006_approvers_and_budgets`) and reported by `GET /users/me` as
`approve_change_sets` (an administrator reports `destructive`; an agent always `none`).

The rule, one function (`ochna_changeset::check_approval`) used by `approve` and by the `abilities` shown to the UI:

1. a **human administrator** may approve anything, permission changes included;
2. otherwise the caller needs `approve_change_sets` that covers the set's risk class (`rewrite` covers `instant`);
3. **permission changes** (and so also anything an administrator-only operation needs) are never covered: an
   administrator is required;
4. **separation of duties:** a designated approver may not approve a set they proposed, or that one of their own agents
   proposed (error `separation_of_duties`). Administrators are exempt: they could make the change directly, and the
   existing single-administrator installations keep working. An undo set is exempt too (it only reverses what was already
   approved);
5. an **agent** never approves, whatever its owner may do.

A level that is too low is `403 approval_level_too_low`; not being an approver at all stays `403 forbidden`.
Schema operations proposed by an agent without administrator rights are applied with the *approval's* authority
(ADR-012 amendment 4, widened from "a human administrator" to "a person who may approve this set"); item operations
still run with the author's own scope. Because the apply re-runs the plan, the risk class that actually ran is checked
against the approver's ability once more and a set that turned out riskier is rolled back (not failed).

`reject` is open to administrators, designated approvers (any level: a veto is safe) and the author. `undo` is open to
administrators, designated approvers and the author, and is applied at once for a person whose ability covers the undo
set's risk class (dropping a field that the set added is `destructive`, so a `destructive` approver or an administrator);
for everyone else the undo set waits. An undo set may carry schema operations for a person without administrator rights,
like an agent's set (their verdict is `needs_approver`), because it only reverses an approved change.

Visibility: administrators and designated approvers see every change set (an approver has to review other people's
proposals, including the item payloads in them); inverses and restored rows stay visible to administrators only. The same
rule serves REST and MCP (`ChangeSetService::can_view` / `list_visible`). Every REST view of a set carries `abilities`
(`approve`, `reject`, `undo`, `undo_applies_now`, each with a reason code), so a UI does not repeat the rules.
`GET /change-sets/{id}/activity` gives the set's activity trail to anyone who may see the set (administrators-only
`/activity` stays as it is; item-write summaries are dropped for non-administrators).

### Budgets

Budgets are per agent and per **UTC day**; `max_runs_per_day` and `max_tokens_per_day` already existed, one is added:

| Field | What is counted | Enforced |
| ----- | --------------- | -------- |
| `max_runs_per_day` | change set **proposals**: `POST /change-sets`, `POST /change-sets/{id}/undo` by an agent, the MCP tool `propose_changes` (one run is one proposal, whatever happens to it, refused ones included) | yes |
| `max_tool_calls_per_day` (new) | MCP `tools/call` requests, any tool (also proposals and reads) | yes |
| `max_tokens_per_day` | model tokens | **no**: tokens are spent in the agent's own runtime, which Ochna cannot see; the field stays stored for a runner that reports usage later |

`NULL` is unlimited, `0` refuses everything. Counters live in `ochna_agent_usage (agent_id, day, proposals, tool_calls,
proposals_denied, tool_calls_denied)`, one row per agent and UTC day, written by a single
`INSERT ... ON CONFLICT DO UPDATE ... WHERE used < limit`: the row lock serialises concurrent requests on any number of
nodes, so a limit is exact (a test fires 24 parallel proposals at a budget of 5 and gets exactly 5). A new day is a new
row: counters reset at 00:00 UTC without a job; old rows are kept (a few bytes per agent and day) and are what a usage
report can read later. Changing a limit takes effect on the next request.

A refused request is `429 agent_budget_exceeded` on REST, and the same error (`status`, `code`, `message`, `details`) as
an `isError` tool result on MCP: `details = {budget, limit, used, resets_at, retry_after}`. It writes the activity
`agent.budget_exceeded` (actor: the agent, item `$agents/<agent id>`) for the first refusal of the day and every 100th
after it, so a runaway agent cannot flood the log. People and API tokens have no budget. `GET /agents`, `GET /agents/{id}`
and the new owner view `GET /agents/mine` (a signed-in person's own agents, read only) carry today's `usage`.

## Consequences

- A non-administrator can be the reviewer of agent changes, bounded by risk class, without being able to manage users,
  roles or tokens. A `destructive` approver is powerful (it can approve drops), which is why it is a separate level.
- Giving the ability to a person who also owns agents is safe: their own agents' sets go to someone else. Installations
  with a single approver still need an administrator for that approver's own agents' changes.
- Approvers see all change sets. Sensitive installations should keep the ability to few roles; item payloads in a set are
  visible to its reviewers.
- Budgets cost one extra write per agent request that counts (a tool call, a proposal); they bound a runaway agent per day
  but are not rate limits (no per-minute window). Per-agent token accounting and a usage history API are follow-ups.
- Both `0005` tables and columns are additive; the role column defaults to `none`, so nothing changes until someone is
  designated.

## Alternatives considered

- **A boolean `can_approve` on roles.** Simpler, but then a reviewer who may add a field could also approve dropping a
  collection. The risk-class scale reuses what the planner already computes.
- **Fine-grained approval permissions (per collection).** Closer to the permission matrix, but a change set mixes
  schema operations (no collection scope) and item operations; a per-class ability is what a reviewer can reason about.
  Per-collection scoping can come later without changing this setting.
- **Applying the approver's own scope instead of the author's.** Rejected again (ADR-012): it would let an agent launder a
  change through a more privileged approver.
- **Counting tokens by response size.** An approximation that would be taken for a real token budget; left out until a
  runner can report real usage.
- **A sliding window or token bucket.** Better burst control, but it needs shared state per request; the per-day counter is
  exact and cheap, and a gateway can rate limit.
