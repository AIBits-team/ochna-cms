# Architecture overview

> Status: **Proposed**. This summarises ADR-001 to ADR-005, which are all still in
> `Proposed` status. Nothing here is final until the ADRs are accepted.

Ochna is a headless CMS written in Rust. Content models are defined at runtime, stored in
PostgreSQL, and exposed through several protocols that share one execution and
permission path.

## Diagram

```
   Editors / admins                     API consumers (apps, sites, SDKs)
          |                                         |
          v                                         v
  +----------------+       +---------------------------------------------+
  | Admin SPA      |       | Protocol adapters (ADR-003)                 |
  | Svelte 5 +     |       |  REST | GraphQL | SOAP | (gRPC, OData later)|
  | SvelteKit      |       +---------------------+-----------------------+
  | static, served |                             |  translate to / from
  | by the binary  |-----public APIs------------>|
  | (ADR-005)      |                             v
  +----------------+       +---------------------------------------------+
                           | Canonical Operation IR                      |
                           +---------------------+-----------------------+
                                                 v
                           +---------------------------------------------+
                           | Enforcement point: authn context,           |
                           | permissions, limits (single place)          |
                           +---------------------+-----------------------+
                                                 v
                           +---------------------------------------------+
        SchemaSnapshot --->| Execution / planner                         |
        (immutable,        +----------+------------------+---------------+
         arc-swap)                    |                  |
              ^                       v                  v
              |            +-----------------+   +------------------+
              |            | Typed tables    |   | Flex (EAV)       |
   rebuild on |            | (ADR-001)       |   | separate service,|
   NOTIFY     |            | transactional   |   | later; hybrid    |
              |            | DDL             |   | collections      |
              |            +--------+--------+   +------------------+
              |                     |
   +----------+---------------------v-----------------------------+
   | PostgreSQL 16: content tables + schema registry (source of   |
   | truth) ; LISTEN/NOTIFY schema invalidation (ADR-002)         |
   +--------------------------------------------------------------+

   Cross-node / cross-service:  NATS JetStream bus     Valkey (cache etc.)
   Split deployment (later):  clients -> Pingora-based gateway -> role-specific
                              processes of the same binary (ADR-004)
```

## Summary of decisions

| ADR | Decision |
| --- | -------- |
| [001](adr/001-storage-modes.md) | Collections are stored as real PostgreSQL tables by default; schema changes are transactional DDL. A schemaless Flex (EAV) store comes later as a separate service, and collections may combine both (hybrid). |
| [002](adr/002-schema-registry-and-snapshots.md) | The schema registry in PostgreSQL is the source of truth. Each node serves requests from an immutable `SchemaSnapshot`, swapped atomically with `arc-swap`, and rebuilt when PostgreSQL `LISTEN/NOTIFY` reports a change. |
| [003](adr/003-operation-ir-and-protocol-adapters.md) | Every protocol adapter converts requests to one canonical Operation IR. A single enforcement point applies permissions before execution. |
| [004](adr/004-single-binary-service-roles.md) | One binary, selectable service roles; all-in-one by default. Split deployment later, behind a Pingora-based gateway, using a NATS JetStream bus. |
| [005](adr/005-svelte-spa-admin.md) | The admin is a Svelte 5 + SvelteKit static SPA, built to `admin/build` and embedded in the binary. |

## Request flow (typical read)

1. An adapter (for example REST) receives a request and authenticates the caller.
2. The request is taken against the current `SchemaSnapshot` and translated to Operation
   IR. The snapshot stays fixed for the whole request.
3. The enforcement point checks the IR against the caller's permissions, and may reject
   or restrict it (for example by removing fields).
4. Execution plans the IR for each collection's storage mode and runs it.
5. The result is mapped back to the protocol's response format.

## Schema change flow

1. An admin changes a collection through the API.
2. In one PostgreSQL transaction: DDL is applied and the schema registry updated, and a
   `NOTIFY` is issued.
3. On commit, every node receives the notification, builds a new `SchemaSnapshot` and
   swaps it in. Requests already running keep their old snapshot.

## Infrastructure

| Component | Used for | Local dev |
| --------- | -------- | --------- |
| PostgreSQL 16 | Content and schema registry, LISTEN/NOTIFY | `infra/docker-compose.yml` or `infra/dev-postgres.sh` |
| NATS JetStream | Event / service bus | `infra/docker-compose.yml` |
| Valkey | Caching and similar ephemeral data (TODO: precise scope) | `infra/docker-compose.yml` |

## Open questions

Each ADR lists its own TODOs. The most cross-cutting ones:

- Can the all-in-one mode run without NATS and Valkey, to meet the 15-minute install
  goal (ADR-004)?
- What are the consistency guarantees across nodes during the window between a schema
  change and snapshot swap (ADR-002)?
- How is the admin embedded at build time, and how do Rust-only contributors build
  without Node (ADR-005)?
