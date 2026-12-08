# Architecture overview

This describes what exists in the repository today (Phase 1, pre-alpha) and how it relates
to the design in the [ADRs](adr/README.md). All five ADRs are still `Proposed`; where the
code does not implement a decision yet, this page says so under
[Not built yet](#not-built-yet).

Ochna is a headless CMS in Rust. Content models ("collections") are defined at runtime
through the API, stored as real PostgreSQL tables, and served over REST with one permission
enforcement point.

## What runs today

```mermaid
flowchart LR
    subgraph Clients
        admin["Admin SPA<br/>(admin/, static site)"]
        sdk["JS SDK<br/>(sdks/js)"]
        other["curl, apps, other HTTP clients"]
    end

    subgraph node["ochna-server (one process, any number of nodes)"]
        rest["REST adapter<br/>routes/: auth, items, schema, admin<br/>+ /openapi.json, /health, /ready"]
        extract["extract.rs<br/>authenticate the request<br/>(JWT, API token, anonymous)"]
        enforce["enforce.rs<br/>single enforcement point<br/>permission to Scope"]
        query["ochna-query<br/>Operation IR, filter language,<br/>SQL compiler and executor"]
        auth["ochna-auth<br/>users, roles, permissions,<br/>tokens, agents, login throttle"]
        schema["ochna-schema<br/>SchemaService, planner,<br/>DDL, immutable SchemaSnapshot"]
    end

    pg[("PostgreSQL 16<br/>c_&lt;collection&gt; tables<br/>ochna_* registry and auth tables")]

    admin --> rest
    sdk --> rest
    other --> rest
    rest --> extract --> auth
    rest --> enforce
    enforce --> auth
    enforce --> query
    query -->|"snapshot (arc-swap)"| schema
    query -->|"parameterised SQL"| pg
    schema -->|"transactional DDL + registry"| pg
    auth --> pg
    pg -. "LISTEN/NOTIFY:<br/>schema version, permissions" .-> node
```

Several nodes can run against the same database: a schema or permission change made through
one node reaches the others through PostgreSQL `NOTIFY` (with a polling fallback), without a
bus or any other service. The Phase 0 exit gate (a collection created on one node is live on
another in under a second) is exercised by `crates/ochna-server/tests/multi_node.rs`.

## Crates

| Crate | Responsibility |
| ----- | -------------- |
| `ochna-core` | Environment configuration (database, bind address, node id), the shared error type, the dynamic `Value` type. |
| `ochna-db` | Connection pool and the embedded registry migrations. |
| `ochna-schema` | Field types and collection definitions, the migration planner (classifies changes as instant, rewrite or destructive; annotation-only changes are instant without SQL), the DDL compiler, the transactional apply service, the immutable `SchemaSnapshot` and cross-node sync (ADR-001, ADR-002). |
| `ochna-query` | The protocol-independent Operation IR (`Read`, `Create`, `Update`, `Delete`), the JSON filter language, and a compiler that validates against a snapshot, applies a permission `Scope` and emits parameterised SQL (ADR-003). It never decides permissions. |
| `ochna-auth` | Users, roles, permissions (field allow-list, row filter, validation, presets), password hashing (Argon2), JWT access tokens, rotating refresh tokens, API tokens, login throttling, first-administrator bootstrap, agents (principals acting for an owner with a cap role, an autonomy level and short-lived `ochna_agt_` tokens, ADR-010), and the in-memory policy engine that reloads on `NOTIFY` (agents get the intersection of owner and cap role). |
| `ochna-audit` | The append-only activity log (`ochna_activity`) and item/schema revisions (`ochna_revisions`) with their own migrations; recorded inside the write's transaction by the enforcement point and the schema apply hook, read through `/activity` and the revision routes ([ADR-009](adr/009-revisions-and-activity-log.md)). |
| `ochna-soap` | The SOAP 1.1 / 1.2 adapter ([ADR-007](adr/007-soap-adapter.md), [soap.md](soap.md)): WSDL/XSD generation from the snapshot, hardened envelope parsing, request decoding into the same operations REST uses, faults, and the REST/SOAP parity helper. It never decides permissions; `ochna-server` mounts it at `/soap`. |
| `ochna-changeset` | Change sets ([ADR-012](adr/012-change-sets.md), [change-sets.md](change-sets.md)): agent writes as stored operation lists that are planned by a rolled-back dry run, decided by a pure autonomy policy (destructive steps and permission changes always need a person), applied in one transaction with the author's permissions, and undone through inverses captured at apply time. Reaches the enforcement point through its `ItemGate` trait; owns its tables and migrations. |
| `ochna-omni` | Omnichannel publishing ([ADR-014](adr/014-omni-publishing.md), [omni.md](omni.md)): channels with encrypted credentials, posts, one delivery per (post, channel) with at-least-once delivery and idempotency, per-channel rate limits and back-off, approvals, adapters for Telegram, Facebook Pages and Mastodon, and the worker. Free of `ochna-server` types; mounted under `/omni` by the server. Owns its tables (`ochna_omni_*`) and migrations. |
| `ochna-mcp` | The MCP adapter ([ADR-011](adr/011-mcp-server.md), [mcp.md](mcp.md)) built on `rmcp`: stateless Streamable HTTP, read-only tools (`describe_schema`, `describe_collection`, `search_items`, `get_item`, `count_items`), `propose_changes` / `get_change_set` / `list_change_sets` over change sets, and `ochna://collections/{name}` resources, result size limits. It never decides permissions: reads and proposals go through a `Backend` trait that `ochna-server` implements on its enforcement point; mounted at `/mcp`. |
| `ochna-server` | The `ochna-server` binary and library: the axum REST adapter, request authentication, the enforcement point that joins `ochna-auth` and `ochna-query`, error mapping, the live OpenAPI generator, the `/change-sets` routes. |

Outside the workspace: `admin/` (the Svelte 5 + SvelteKit admin, a static site, ADR-005),
`sdks/js` (`@ochna/client`, a typed client and type generator), `infra/` (compose, Dockerfile,
local PostgreSQL script).

## Request flow (an item read)

1. `GET /items/article` arrives at a REST handler in `ochna-server`.
2. The request is authenticated: no header means the anonymous **Public** role, `Bearer <JWT>`
   a user, `Bearer ochna_pat_...` an API token. A bad credential is a `401`, never anonymous.
3. The handler takes the node's current `SchemaSnapshot` (one immutable value for the whole
   request) and asks the enforcement point (`enforce.rs`) for the caller's permission on
   `(collection, read)`.
4. The enforcement point turns the permission into a `Scope` (readable fields, row filter) and
   builds an Operation IR request; `ochna-query` validates it against the snapshot, applies the
   scope, compiles parameterised SQL and runs it. Writes also run their scope and validation
   checks inside the same transaction.
5. The rows are returned in the `{data, meta}` envelope.

Permissions are decided in exactly one place (`enforce.rs`) and applied by the query crate, so
a future protocol adapter only translates its wire format to the IR and back (ADR-003).

## Schema change flow

1. An administrator calls `POST /schema/collections` (or a field endpoint).
2. The planner classifies each operation. Instant changes run at once; rewrite and destructive
   ones need `confirm=true` and can be previewed with `dry_run=true`.
3. In **one** PostgreSQL transaction, under an advisory lock: the DDL, the registry rows, the
   version bump and a journal entry commit together, and a `NOTIFY` is sent. A failed change
   leaves nothing behind.
4. The node that applied the change swaps in the new snapshot immediately; every other node
   receives the notification (debounced 100 ms by default, polled every 5 s as a fallback),
   builds a new snapshot and swaps it in. Requests already running keep the old one.

Details: [api-phase0.md](api-phase0.md) (schema API) and [api-phase1.md](api-phase1.md)
(authentication, items, administration, OpenAPI).

## Change set flow (agent writes)

1. A caller posts operations to `/change-sets`. `ochna-changeset` runs them in a transaction
   that is always rolled back: schema operations through `SchemaService::apply_in`, item
   operations through `Enforcer::write_in` with the author's scope. The plan records class,
   affected rows, permission verdict and failures per operation.
2. `decide(plan, autonomy)` returns auto-apply, needs-approval or refused. Until agent accounts
   exist, nobody has an autonomy level, so every set waits for an administrator.
3. Approve runs the same code in one committed transaction, after checking that the schema
   version still matches the plan (re-planning, or a conflict, if not), and stores an inverse per
   operation. Undo applies the inverses as a new change set.

## Decisions and their state

| ADR | Decision | State in code |
| --- | -------- | ------------- |
| [001](adr/001-storage-modes.md) Storage modes | Real PostgreSQL tables by default; Flex (EAV) and hybrid collections later. | Typed tables are implemented (`c_<name>`). Flex collections (`mode: flex`, [flex.md](flex.md)) are implemented: the EAV engine `ochna-flex` ([ADR-008](adr/008-flex-eav-service.md)) with its own database, wired into the schema registry and the enforcement point; hybrid collections do not exist. Flex gaps closed in [ADR-018](adr/018-flex-unique-promotion-and-relations.md): unique attributes, promotion of a flex collection to typed, relations across stores with REST `expand`. |
| [008](adr/008-flex-eav-service.md) Flex EAV service | Typed value tables per type plus a JSONB projection in a separate database, same Operation IR and `Scope` as typed collections, Unix socket or TCP. | Engine + server integration (modes, REST, GraphQL, SOAP, OpenAPI) + tests + benchmark; unique attributes and promotion to typed are built ([ADR-018](adr/018-flex-unique-promotion-and-relations.md)); the gRPC service and hybrid collections are not. |
| [002](adr/002-schema-registry-and-snapshots.md) Registry and snapshots | The registry in PostgreSQL is the source of truth; nodes serve from an immutable snapshot rebuilt on `NOTIFY`. | Implemented. |
| [003](adr/003-operation-ir-and-protocol-adapters.md) Operation IR | Every protocol converts to one IR; one enforcement point. | IR, enforcement point and the REST, GraphQL (`POST /graphql`, [ADR-006](adr/006-graphql-adapter.md)) and SOAP ([ADR-007](adr/007-soap-adapter.md)) adapters are implemented. |
| [004](adr/004-single-binary-service-roles.md) One binary, service roles | All-in-one by default; split deployment later behind a gateway, with NATS. | One all-in-one process. No role selection, gateway or bus. |
| [005](adr/005-svelte-spa-admin.md) Svelte SPA admin | Static Svelte 5 + SvelteKit SPA embedded in the binary. | The SPA exists and works against the real API (and an in-memory mock). It is **not** embedded or served by the binary; it is a separate static site. |
| [012](adr/012-change-sets.md) Change sets | Agent writes are planned, decided by autonomy level, applied in one transaction with the author's scope, and undoable. | Implemented (`ochna-changeset`, `/change-sets`). Permission operations are planned but cannot be applied yet; publish operations apply on collections with a content workflow. Agent authors, autonomy from agent accounts and activity logging wired in (ADR-012 amendment). |
| [013](adr/013-content-workflow.md) Content workflow | Opt-in draft/publish status per collection, drafts hidden by one filter in the enforcement point, a `publish` permission, scheduled publishing claimed with `SKIP LOCKED`. | Implemented for typed collections and (without scheduling) flex, in REST, GraphQL and SOAP. See [content-workflow.md](content-workflow.md). |
| [014](adr/014-omni-publishing.md) Omni publishing | Channels, posts and deliveries; claim with `SKIP LOCKED`, idempotency key stored before the call, per-platform handling of a lost answer, AEAD vault. | Implemented (`ochna-omni`, `/omni`), tested against local mocks of the three platforms; not run against the real ones. No admin UI. |

## Not built yet

- gRPC and OData adapters. REST, GraphQL ([graphql.md](graphql.md)) and SOAP ([soap.md](soap.md)) exist.
- Hybrid collections (designed in [ADR-018](adr/018-flex-unique-promotion-and-relations.md), not built), promotion of a single flex attribute, typed to flex, foreign-key integrity for relations and SOAP/nested relation access (Flex collections, unique attributes, promotion of a whole collection and convention relations exist, see [flex.md](flex.md)).
- Service roles, the split deployment and the Pingora gateway.
- NATS JetStream and Valkey: the compose file can start them (`--profile bus`), but the server
  does not connect to them, and the all-in-one server needs only PostgreSQL.
- Embedding the admin in the server binary (so that one process serves both the API and the UI).
- Relations between collections (`501 not_supported`), file storage, omni-channel publishing, content versions of published items, plugins. See the [roadmap](roadmap.md).
- TLS termination in the server (use a reverse proxy). TLS to PostgreSQL works (rustls, system certificate store).
