# ADR-011: MCP server for agents: read tools over Streamable HTTP, schema annotations

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** Ochna maintainers

## Context

Phase 2.5 ("agentic Ochna") lets external AI agents (Claude Code, Claude Desktop, Cursor and others) work with the content
model. The plan fixes three constraints: agents never write directly (every agent write becomes a change set with a risk
class, preview, stored inverse and undo, handled by `ochna-changeset`), agents see exactly what their credential may see,
and destructive steps and permission changes always need a person.

The Model Context Protocol (MCP) is the common way such agents discover and call tools. Its current transport for remote
servers is Streamable HTTP: JSON-RPC messages POSTed to one endpoint, answered with JSON or an SSE stream. The protocol
revision `2026-07-28` makes the transport stateless (no `initialize` handshake and no `Mcp-Session-Id` are needed; each
request carries its own metadata); older revisions (`2025-11-25` and earlier) use the `initialize` handshake.

Agents also need context that the schema alone does not give: what a collection is for, and how its fields should be
treated. That context belongs to the administrators of the content model, next to the definitions, and must not change
the database.

ADR-003 requires every protocol adapter to go through the single enforcement point; GraphQL (ADR-006) and SOAP (ADR-007)
already do.

## Decision

We will add the crate `ochna-mcp`, an MCP protocol adapter built on the official Rust SDK `rmcp` (3.x, features `server`
and `transport-streamable-http-server`), mounted by `ochna-server` at `/mcp` on the existing axum server.

- **Transport.** Streamable HTTP, **stateless**: rmcp's `NeverSessionManager`, legacy session mode off, JSON responses
  (no SSE streams, no server-initiated messages). The newest revision implemented is `2026-07-28` (`server/discover`,
  per-request metadata); `2025-11-25` and older clients that send `initialize` are negotiated too. Every POST is answered
  on its own, so `/mcp` scales across nodes without sticky sessions.
- **Authentication.** The same bearer credentials as REST (JWT access tokens and API tokens) through the same
  `extract::authenticate`. A request without a credential is `401` with `WWW-Authenticate: Bearer` unless
  `OCHNA_MCP_ALLOW_ANONYMOUS=true`, which serves it with the Public role's permissions (reads only, like anonymous REST).
  An optional `Host` allow-list (`OCHNA_MCP_ALLOWED_HOSTS`) protects against DNS rebinding.
- **Enforcement.** `ochna-mcp` contains no authorisation. It talks to a `Backend` trait that `ochna-server` implements on
  its `Enforcer`: reads go through `Enforcer::read`, the visible part of the model through `Enforcer::readable_fields`
  (both the same code paths REST uses). Errors are rendered by `ApiError::into_response`, so a tool reports the same
  `code`, `message`, status and `details` a REST client would get.
- **Tools (read-only, `readOnlyHint: true`).** `describe_schema`, `describe_collection` (fields, types, annotations,
  filter operators per field), `search_items` (REST filter JSON, `fields`, `sort`, `limit` 1 to 100, default 20, `page`),
  `get_item`, `count_items`. Results are structured JSON (`structuredContent`, plus the same JSON as text for older
  clients). Tool failures are tool results with `isError: true` and `{"error": {...}}`, not JSON-RPC errors, so the agent
  can read and correct them.
- **Resources.** `ochna://collections/{name}` (a template plus one listed resource per collection the caller may read),
  returning the `describe_collection` JSON.
- **Size limits.** A result is at most `OCHNA_MCP_MAX_RESULT_BYTES` (64 KiB); string values in `search_items` are cut at
  `OCHNA_MCP_MAX_VALUE_CHARS` (4000); items that do not fit are dropped from the end of the page. Every cut is flagged
  with `truncated: true` and a `notes` entry telling the agent how to get the rest.
- **Prompt-injection hygiene.** The server instructions and every result containing items say that stored values are
  data, not instructions. Annotations are written by administrators but are also presented as data.
- **Schema annotations.** Collections and fields get optional `description` and `agent_hint` (plain text, at most 2000
  characters, trimmed, empty means none), stored in new registry columns (migration
  `crates/ochna-db/migrations/0003_annotations.sql`; 0002 was taken by flex collections). They are part of
  `CollectionDef` / `FieldDef` and therefore of `SchemaSnapshot`, the REST schema API (`POST`/`PATCH` on collections and
  fields), OpenAPI (`description`, `x-agent-hint`) and the admin collection builder. The planner turns an annotation
  change into the operation `set_annotations`, class `instant`, which compiles to **no SQL**; the schema version still
  advances so every node picks it up. Annotations never change the class of a change that has other parts.
- **Writes come later.** There is no write tool. Once `ochna-changeset` is merged, a `propose_changes` tool will be added
  to `ochna-mcp`: it takes a list of content operations (and later schema operations), calls a new
  `Backend::propose` that `ochna-server` implements by creating a change set through the changeset service for the
  caller's `Accountability` (an agent account from `ochna-auth`), and returns the change set id, its risk class
  (`instant` < `rewrite` < `destructive`, from the `ochna-schema` planner) and the preview. Applying it stays governed by
  the agent's autonomy level (`suggest` | `draft` | `edit` | `publish`, default `draft`); destructive steps and permission
  changes always wait for a person. The tool will be annotated `readOnlyHint: false, destructiveHint: false`, because it
  only proposes. Nothing else in the adapter changes: the `Backend` seam is where the server plugs it in.
  *Update (Phase 2.5 integration):* done as `propose_changes` (content and schema operations), `get_change_set` and
  `list_change_sets`, through `Backend::propose_changes` / `get_change_set` / `list_change_sets` (default
  `not_supported`); see the amendment in [ADR-012](012-change-sets.md#amendment-phase-25-integration).

## Consequences

- Agents can explore and query the content model with exactly the permissions of their token; REST and MCP cannot
  disagree about permissions because they share the enforcement point and error rendering. A parity test asserts it.
- Stateless operation keeps `/mcp` horizontally scalable and simple, but excludes server-initiated features
  (notifications such as `resources/list_changed`, sampling, elicitation). Clients re-list tools and resources instead.
- `rmcp` becomes a dependency (and with it its transitive crates); upgrades follow the MCP specification's pace.
- The registry has two new nullable columns on `ochna_collections` and `ochna_fields`. Annotations are cheap to change
  and never touch user tables.
- The adapter's `describe_*` output is a second rendering of the schema (beside OpenAPI and GraphQL SDL); it must be kept
  in step when field types or filter operators change.
- Anonymous access is off by default. Turning it on exposes what the Public role can read to any MCP client that can
  reach the server.

## Alternatives considered

- **Hand-written JSON-RPC handler.** Fewer dependencies, but the protocol (versions, discovery, content shapes,
  transport rules) moves quickly; the official SDK tracks it and is what clients test against.
- **Stateful sessions (`Mcp-Session-Id`).** Would allow server-initiated notifications, but needs sticky routing or a
  shared session store across nodes and adds nothing for read-only tools.
- **Separate MCP process or port.** Would duplicate authentication and configuration; mounting on the axum router reuses
  both, like GraphQL and SOAP.
- **Expose REST through a generic OpenAPI-to-MCP bridge.** Gives agents dozens of low-level endpoints, no annotations, no
  size limits and no place for the later change-set flow.
- **Annotations in a separate table or in OpenAPI only.** Keeping them in `CollectionDef` makes them travel with the
  snapshot to every node and every adapter at no extra cost.
- **Treating annotation edits as schema-neutral (no version bump).** Nodes would not learn about them until the next
  real change; bumping the version reuses the existing invalidation.
