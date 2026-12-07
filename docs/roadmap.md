# Roadmap

> Status: planning. Timelines are targets, not commitments, counted in months from
> project start. Each phase ends with an **exit gate**: a concrete, demonstrable
> criterion that must hold before the phase is considered complete.

| Phase | Name | Months | Exit gate |
| ----- | ---- | ------ | --------- |
| 0 | Foundations | 0-1 | A collection created on one node is live on a second node in under 1 second |
| 1 | Core MVP | 1-3 | Install to working API in 15 minutes, and permission matrix tests pass |
| 2 | Mesh API and Flex | 3-5 | Three protocols agree on a conformance suite |
| 3 | Content, publishing, AI panel | 5-8 | Chaos test passes; a three-platform post is published; a non-developer adds a field via the agent panel |
| 4 | Ecosystem and 1.0 | 8-12 | A third-party WASM plugin runs; load test passes; security audit completed |

## Phase 0 - Foundations (months 0-1)

Repository, tooling and CI; the schema registry, `SchemaSnapshot` and invalidation
mechanism (ADR-002); transactional DDL for typed tables (ADR-001); local development
infrastructure.

**Exit gate:** a collection created on one node is live on a second node in under one
second.

## Phase 1 - Core MVP (months 1-3)

Typed-table collections with CRUD, the Operation IR and enforcement point (ADR-003) with
the first adapter(s), authentication and permissions, the admin SPA basics (ADR-005),
and the all-in-one binary (ADR-004).

**Exit gate:** a new user can go from install to a working API in 15 minutes, and the
permission matrix tests pass.

## Phase 2 - Mesh API and Flex (months 3-5)

The remaining protocol adapters (REST, GraphQL, SOAP), the `conformance/` suite, and the
Flex (EAV) service with hybrid collections (ADR-001).

**Exit gate:** the three protocols agree on a conformance suite.

## Phase 3 - Content, publishing, AI panel (months 5-8)

Content workflows and publishing, an AI/agent panel in the admin, and resilience work.

**Exit gate:**

- a chaos test passes (TODO: define the failure scenarios and pass criteria);
- a post is published to three platforms (TODO: name the platforms);
- a non-developer adds a field through the agent panel (TODO: define the acceptance
  procedure).

## Phase 4 - Ecosystem and 1.0 (months 8-12)

Plugin system (WASM), SDKs, split deployment behind the gateway (ADR-004), hardening and
the 1.0 release.

**Exit gate:**

- a third-party WASM plugin works (TODO: define the plugin API and the meaning of
  "third-party");
- a load test passes (TODO: define workload and target numbers);
- a security audit is completed (TODO: scope and auditor).

## Cross-cutting

- Licence: to be decided. Must be settled before the first public release.
- The scope listed under each phase is indicative and will be refined as the ADRs are
  accepted and design work proceeds; the exit gates are the fixed points.
