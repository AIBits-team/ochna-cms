# ADR-004: One binary with service roles

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

Ochna must be easy to install and run for a small site (one machine, one process to
manage) and also scale to larger deployments where parts of the system (API serving,
background work, schema management, Flex storage) are separated and scaled independently.
The roadmap's Phase 1 gate is that a new user can go from install to a working API in
15 minutes, which argues for minimal moving parts by default.

Running several nodes also requires a way to coordinate: schema invalidation (ADR-002),
background jobs, events, and later replication of changes between services.

## Decision

1. We ship **one binary**. What it does is selected by **service roles** configured at
   startup (for example API serving, background workers, schema/migration management).
   The exact role set is TODO and to be defined with the first implementation.
2. The default is **all-in-one**: with no configuration, a single process runs every
   role. This is the supported way to run in the MVP.
3. **Split deployment comes later.** The same binary is started several times with
   different roles. In front of split deployments sits a **Pingora-based gateway** for
   routing and load balancing.
4. Inter-service communication and events use a **NATS JetStream bus**. PostgreSQL
   remains the source of truth and keeps its own role in schema invalidation
   (ADR-002); Valkey serves caching and similar ephemeral needs. TODO: define exactly
   which concerns use NATS, Valkey and PostgreSQL features.

Code is structured so that roles communicate through interfaces that work both
in-process and over the bus, so all-in-one and split modes share the same code.

## Consequences

- Simple operations by default: one artifact, one container image (see infra/Dockerfile),
  one thing to upgrade.
- Scaling out later does not require a rewrite or a different product, but only if the
  in-process boundaries are kept clean from the start; this is an ongoing discipline and
  costs some design effort in the MVP.
- Even all-in-one deployments depend on PostgreSQL, NATS JetStream and Valkey as
  external services (see infra/docker-compose.yml). TODO: decide whether the all-in-one
  mode can run without NATS and Valkey (for example an embedded bus) to meet the
  15-minute install gate.
- The binary contains code for every role, so it is larger and the attack surface of a
  role-restricted node includes code it does not use. Mitigation: disable roles
  explicitly.
- The gateway is a future component and an additional dependency; whether it is part of
  the same binary is TODO.
- Version skew between nodes during rolling upgrades needs rules (compatibility of
  messages and schema snapshots). TODO.

## Alternatives considered

- **Microservices from the start.** Maximum separation, but heavy operations for small
  users and slow development; contradicts the install-to-API goal. Rejected.
- **Monolith with no role concept.** Simplest, but forces a refactor when scaling
  independently is needed. Rejected.
- **Separate binaries per service.** Clear boundaries, but more artifacts to build,
  version and ship; one binary with roles gives the same flexibility with less overhead.
- **A different gateway (for example Envoy or nginx).** Possible and operationally
  familiar, but the Pingora-based option keeps the stack in Rust and allows custom
  routing logic. To be validated. TODO: confirm when the split deployment is designed.
- **A different message bus.** Not evaluated in depth; NATS JetStream was chosen as a
  project constraint. TODO: record the comparison if the choice is questioned.
