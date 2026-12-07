# ADR-002: Schema registry as source of truth, immutable SchemaSnapshot

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

Every request in Ochna depends on knowledge of the content model: which collections and
fields exist, their types, relations, validation and permissions. APIs are generated from
this model (ADR-003), so it is read on the hot path of every request, while changes to it
are rare but must become visible consistently on every node of a deployment (ADR-004).

Reading the model from the database on each request would be slow and would couple
request latency to the catalogue. Caching it naively risks stale or half-updated views,
where one request sees a mix of old and new definitions.

## Decision

1. The **schema registry**, stored in PostgreSQL, is the single source of truth for the
   content model. Physical DDL (ADR-001) and registry updates commit in the same
   transaction.
2. At runtime each node holds a **SchemaSnapshot**: an immutable, fully built, internally
   consistent in-memory representation of the registry. A request takes one snapshot at
   its start and uses it for its whole lifetime; it never observes a partial change.
3. Snapshots are published through **`arc-swap`**: when a new snapshot is built, it
   replaces the current one atomically with a pointer swap. Readers are lock-free; old
   snapshots are freed when the last in-flight request drops them.
4. **Invalidation uses PostgreSQL LISTEN/NOTIFY.** A schema-changing transaction issues a
   NOTIFY on commit; every node listens, rebuilds a new snapshot from the registry, and
   swaps it in. Nodes also reload on startup and on listener reconnect, so a missed
   notification cannot leave a node permanently stale.

The roadmap gate for Phase 0 is that a collection created on one node is live on a second
node in under one second.

## Consequences

- Hot-path reads need no locks and no database round-trip for schema information.
- Request handling is easy to reason about: a snapshot is a value, so concurrent schema
  changes cannot corrupt an in-flight request.
- Nodes are eventually consistent with each other: for a short window after a change,
  different nodes may serve different snapshots. Clients may need to tolerate this.
  TODO: define the expected bound and behaviour (e.g. snapshot version in responses).
- Rebuilding a snapshot costs time and memory proportional to the model size; the memory
  of two snapshots coexists briefly during a swap. TODO: measure for large models.
- NOTIFY is not durable: notifications are lost while a listener is disconnected, and
  payloads are size-limited. The design therefore needs the reload-on-reconnect behaviour
  above, and a version number in the registry so nodes can detect that they are behind.
- LISTEN/NOTIFY needs a dedicated, non-pooled connection per node (poolers in transaction
  mode do not support it). TODO: document deployment constraints.
- Registry DDL and NOTIFY must be committed atomically; schema changes are therefore
  serialised through one code path. TODO: define locking to prevent concurrent
  conflicting changes.

## Alternatives considered

- **Query the registry on every request.** Simple and always fresh, but adds latency and
  load to every request. Rejected.
- **Mutable shared cache with fine-grained locks (e.g. `RwLock`).** Readers contend with
  writers, and consistency across multiple lookups within one request is harder to
  guarantee. Rejected in favour of immutable snapshots.
- **Invalidation via a message bus (NATS) instead of NOTIFY.** Viable and a natural fit
  for split deployments (ADR-004), but adds a dependency to the critical schema path and
  loses the property that notification is tied to the database commit. May be added as an
  additional transport later. TODO: revisit when the split deployment is designed.
- **Polling the registry version.** Robust but trades latency against load; it is kept
  as a fallback complementing NOTIFY, not as the primary mechanism.
- **Restarting nodes on schema change.** Simple but disruptive; incompatible with
  the goal of live schema changes.
