# ADR-003: Canonical Operation IR, protocol adapters, single enforcement point

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

Ochna aims to expose the same content through several protocols: REST, GraphQL and SOAP
initially, with gRPC and OData considered later. If each protocol is implemented
independently against the storage layer, behaviour diverges: validation, filtering,
pagination semantics and, most importantly, permission checks end up duplicated and
inconsistent. A permission bug in one protocol becomes a security hole even if the others
are correct.

## Decision

1. We define one **canonical Operation IR**: a protocol-independent, typed representation
   of an operation on content (read with filters, sorting and pagination, create, update,
   delete, relation traversal, and so on), expressed against the collections and fields
   of a SchemaSnapshot (ADR-002).
2. Each protocol is a thin **adapter** that does only two things: translate an incoming
   protocol request into Operation IR, and translate the IR result (or error) back into
   the protocol's response format. Initial adapters: REST, GraphQL, SOAP. Later
   candidates: gRPC, OData.
3. All operations pass through **a single enforcement point** between the adapters and
   execution. Authentication context, permission rules, field-level restrictions and
   limits are applied there, to the IR, and nowhere else. Adapters must not perform
   authorisation and must not bypass this point; execution code is not reachable except
   through it.
4. Execution (planning the IR against the storage modes of ADR-001) happens behind the
   enforcement point and is shared by all protocols.

The roadmap gate for Phase 2 is that the three protocols agree on a conformance suite
(`conformance/`): the same scenarios, run through each adapter, must give equivalent
results, including permission outcomes.

## Consequences

- Permissions are implemented and audited once. Adding a protocol cannot weaken them,
  provided it only produces IR.
- Behaviour is consistent across protocols, and a conformance suite can be written
  against the IR semantics.
- The IR becomes a central, load-bearing abstraction. Its design determines what every
  protocol can express; a poorly chosen IR is expensive to change. It needs careful
  design and versioning discipline. TODO: define the IR's stability rules.
- Protocol features without a natural IR equivalent (GraphQL selection sets and
  subscriptions, SOAP envelopes and faults, OData query options) need explicit mapping
  or must be documented as unsupported.
- Some protocol-specific optimisation opportunities are harder to exploit through a
  generic IR. We accept this cost for consistency, and revisit with measurements.
- The enforcement point is on the critical path of every request and must be fast; rules
  are evaluated against data the snapshot provides.

## Alternatives considered

- **Independent implementation per protocol.** Fastest to start, but duplicates logic
  and risks inconsistent permission checks. Rejected.
- **GraphQL as the internal canonical form, with other protocols translated to GraphQL.**
  Reuses an existing query language, but ties the core to GraphQL's model and its
  execution semantics, and is awkward for writes and for SOAP. Rejected.
- **REST as the canonical form.** Same coupling problem in the other direction;
  not expressive enough for nested queries. Rejected.
- **Permission checks in the storage layer only (for example PostgreSQL row-level
  security).** Strong guarantees at the data layer but harder to express field-level and
  protocol-aware rules and to give useful errors; also does not cover non-PostgreSQL
  storage such as Flex. May be used as defence in depth, TODO: evaluate.
- **Per-adapter checks via a shared library.** Better than copy-paste but relies on every
  adapter remembering to call it. Rejected in favour of a structural single point.
