# ADR-001: Storage modes - typed tables, Flex EAV, and hybrid

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

Ochna is a headless CMS whose content models (collections and fields) are defined by
users at runtime, not at compile time. The storage layer has to turn those models into
something PostgreSQL can store, index, constrain and query efficiently.

Two usage patterns pull in different directions:

- Structured, high-volume, query-heavy content (articles, products, orders) benefits from
  real columns, constraints, foreign keys and ordinary indexes, and from the planner
  being able to use them.
- Highly dynamic, sparse or rapidly changing content (per-tenant custom attributes,
  experimental models, imported data of unknown shape) benefits from adding fields
  without schema changes or table rewrites.

PostgreSQL supports transactional DDL, so schema changes can be applied atomically with
the metadata that describes them.

## Decision

We will support multiple storage modes, selected per collection:

1. **Typed tables (default).** Each collection maps to a real PostgreSQL table with typed
   columns. Creating or altering a collection or field runs DDL inside a single
   transaction together with the update to the schema registry (see ADR-002), so the
   catalogue and the physical schema cannot diverge: either both change or neither does.
2. **Flex (EAV), later.** An entity-attribute-value style store for dynamic, sparse
   content, delivered as a **separate service** rather than part of the core path. It is
   explicitly deferred (roadmap Phase 2) so that the core MVP is not shaped by its
   constraints.
3. **Hybrid.** A collection may combine typed columns for stable, queried fields with
   Flex storage for the dynamic remainder, behind the same collection and Operation IR
   interface (see ADR-003) so API consumers do not see the difference.

The storage mode is an implementation detail of a collection; the Operation IR and the
protocol adapters address collections and fields, not tables.

## Consequences

- Typed-table collections get the full benefit of PostgreSQL: constraints, foreign keys,
  indexes, query planning, and the ability to inspect data with plain SQL.
- Schema changes are atomic and visible to all nodes via the invalidation mechanism in
  ADR-002. DDL takes locks, so some changes (for example rewriting a large table) need
  care, online-migration strategies and guard rails. TODO: define which field changes are
  allowed online.
- A large number of collections means a large number of tables; limits and operational
  behaviour at that scale are unknown. TODO: measure.
- Flex is not available in the MVP. Users who need schemaless content in early versions
  must model it with typed fields (for example a JSON field type, TODO: decide whether
  the typed mode offers one).
- The hybrid mode requires a clear contract for joins, filtering and permissions across
  the two stores; this is deferred with Flex and is an open design question.
- Running Flex as a separate service adds a network hop and a consistency boundary
  between typed and Flex data in hybrid collections. TODO: define transactional
  guarantees (likely weaker than within a single PostgreSQL transaction).

## Alternatives considered

- **Single JSONB document column per collection.** Simplest to implement and no DDL, but
  weak constraints, harder indexing and statistics, and no foreign keys. Rejected as the
  default; JSONB remains a possible field type.
- **EAV only.** Maximum flexibility, but poor query performance and complex SQL for
  common operations, and weak typing at the database level. Rejected as the default,
  kept as the opt-in Flex mode for the cases where it fits.
- **Typed tables only, no dynamic mode.** Simplest and fastest to build, but leaves no
  answer for genuinely dynamic content. Not rejected outright: it is the MVP scope, and
  Flex is added later.
- **A different primary database.** Not considered; PostgreSQL is a project constraint
  (it also provides LISTEN/NOTIFY used in ADR-002).
