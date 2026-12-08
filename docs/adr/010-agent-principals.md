# ADR-010: Agents as principals with an owner, a permission cap and an autonomy level

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** Ochna maintainers

## Context

Phase 2.5 makes AI agents first-class users of Ochna: they read and write content through
the same APIs as people (REST, GraphQL, SOAP and the planned MCP server), and their changes
flow through change sets that a human may have to approve. Today a caller is either
anonymous or a user (interactive session or a static `ochna_pat_` API token that acts as the
user with the user's full role). Giving an agent a user's API token has three problems:

- the agent gets **all** of the user's rights, including administrator rights;
- nothing in a request says that an agent, not the person, acted, so audit records and the
  change-set engine cannot treat agent writes differently;
- API tokens are long-lived by default, which is the wrong default for automated callers
  whose credentials end up in job runners and prompts.

Constraints: permissions are decided in one place (ADR-003, `PolicySnapshot::resolve` plus
`enforce.rs`); permission changes reach every node through `NOTIFY ochna_auth`; the auth
crate owns its embedded migrations and released steps must never change.

## Decision

We will model an **agent** as a principal that always acts on behalf of exactly one **owner**
(a user), stored in `ochna_agents` (migration step `0004_agents`): name, description,
`owner_user_id`, `status` (`active` | `paused`), `autonomy_level`, an optional `cap_role_id`
and nullable daily budgets (`max_runs_per_day`, `max_tokens_per_day`, stored only for now).

**Tokens.** Agents authenticate with their own bearer tokens, `ochna_agt_<43 chars>`, stored
like API tokens (sha256 only, display prefix, expiry, last use, revocation) in
`ochna_agent_tokens`. They are short-lived by default: without an explicit expiry a token
expires after `OCHNA_AGENT_TOKEN_TTL_SECS` (24 hours). Every request with an agent token
re-reads the token, agent, owner and both roles from the database, so revoking a token,
pausing the agent, suspending or deleting the owner, changing the owner's role or changing
the cap role take effect **on the next request**. Permission edits already reach every
node's policy snapshot through the existing `NOTIFY` reload. A paused agent gets `403`; a
revoked token, an unknown token or an inactive owner gets `401 token_invalid`, an expired
token `401 token_expired`. Deleting the owner deletes the agent and its tokens; a role used
as a cap cannot be deleted (`409 role_in_use`), because removing the cap would silently widen
the agent's rights.

**Accountability.** `Accountability` gains `agent_id`, `on_behalf_of`, `autonomy` and
`agent_cap` (all `None` for humans and omitted from its JSON form). For an agent, `user_id` and
`role_id` are the owner's, so `$CURRENT_USER` in permission filters means the owner;
`actor()` returns `Actor::Agent { id, owner }`. `AutonomyLevel` (`suggest < draft < edit <
publish`, default `draft`) lives in `ochna-auth`; this crate only stores and carries it, the
change-set engine decides what each level permits.

**Effective permissions = owner's role intersected with the cap role.** For each
`(collection, action)`:

- allowed only if both sides allow it;
- `fields` is the intersection (the owner's order);
- the row `filter` and the `validation` are the `_and` of both sides;
- `presets` are the owner's, then the cap's on top (the cap wins on a conflicting key).

A side whose role has `admin_access` allows everything, with one exception chosen for
safety: an admin owner counts as unrestricted **only when the agent has a cap role**. An
admin-owned agent with no cap gets only the stored permission rows of the owner's role
(normally none), so it can do nothing with content until an administrator gives it a cap.
A cap of `None` on a non-admin owner adds no restriction (the owner's role only).

**Never admin by accident.** An agent is an administrator (unrestricted, admin endpoints)
only when **both** the owner's role and the cap role have `admin_access`. Its `app_access` is
likewise the intersection. Even then an agent is refused (`403`) on the endpoints that
manage identities and permissions: `/agents/**`, `/roles/**` (with permissions), `/users/**`
and `/tokens/**`. An agent therefore cannot change who may do what, mint a user API token
that escapes its cap and its attribution, or manage agents; permission changes always need
a person.

**Administration.** Agents are managed by administrators only, over `GET/POST /agents`,
`GET/PATCH/DELETE /agents/{id}`, `POST /agents/{id}/pause|resume`,
`GET/POST /agents/{id}/tokens` (the secret is returned once) and
`DELETE /agents/{id}/tokens/{tid}`, listed in `/openapi.json`, and in an Agents page of the
admin SPA. Owner self-service (an app user managing their own agents) is left for later.

## Consequences

- Agent writes are attributable (`Actor::Agent`) and carry an autonomy level for the
  change-set and audit work of Phase 2.5, without a second permission system.
- An agent can never exceed its owner, and a cap role gives a reviewable, reusable ceiling
  ("what agents may touch") that does not depend on who owns the agent.
- Every agent request costs one database round trip for verification (like API tokens);
  in exchange there is no revocation lag and no need for a token denylist.
- An admin-owned agent without a cap is useless by design; the admin UI and docs must say
  so. Intersecting filters with `_and` may produce filters that match nothing; that is the
  correct, fail-closed outcome.
- `$CURRENT_USER` resolves to the owner, so per-owner row rules apply to the owner's agents;
  rules that must distinguish agents need a future `$CURRENT_AGENT` variable.
- Budgets are stored but not enforced (since ADR-015 `max_runs_per_day` counts proposals and a new
  `max_tool_calls_per_day` counts MCP tool calls; both are enforced, `max_tokens_per_day` still is not); a
  usage history is follow-up work, as are owner self-service, per-agent IP restrictions and rotating tokens.

## Alternatives considered

- **Agents as ordinary users with their own role.** Simple, but the agent's rights would no
  longer be bounded by a person, nobody is accountable for it, and "acting on behalf of"
  disappears from audit records.
- **API tokens with scopes.** Narrowing a user's token with per-token scopes would duplicate
  the permission model (fields, filters, presets) in a second format. Reusing roles as caps
  keeps one model and one editor.
- **Union or owner-only semantics, or admin inheritance.** Letting an admin owner make the
  agent an admin (or treating a missing cap as "inherit everything") is convenient but turns
  a leaked agent token into an administrator credential; we chose the fail-closed rule.
- **Reusing `ochna_api_tokens` with an `agent_id` column.** It would mix two kinds of token in
  queries that today assume one owner per token (listing, user deletion, owner changes); a
  separate table keeps both paths simple, while reusing the same hashing and generation code.
- **Stateless signed agent tokens (JWT).** No database lookup per request, but revocation,
  pause and owner changes would lag until expiry; agents need immediate cut-off.
