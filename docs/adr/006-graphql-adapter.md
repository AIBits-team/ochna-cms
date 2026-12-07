# ADR-006: GraphQL adapter on a dynamic schema

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

ADR-003 makes every protocol a thin adapter over the Operation IR with one enforcement point.
GraphQL is the second adapter after REST. Ochna's collections are defined at runtime in the
schema registry (ADR-002), so the GraphQL schema cannot be known at compile time, and it must
follow schema changes without a restart. GraphQL also brings problems REST does not have:
queries of unbounded depth, relation fan-out (N+1), per-field errors, and an introspection
endpoint that can disclose the data model.

## Decision

1. A new crate `ochna-graphql` builds an `async-graphql` **dynamic schema** from the live
   `SchemaSnapshot`: per collection an object, a page type, a typed filter input mirroring the
   filter language (`_and`/`_or`/`_not` and every operator), sort and write inputs, list and get
   queries, and create/update/delete mutations including bulk ones. The schema is built once per
   schema version and cached (as the OpenAPI document is), so a new field is visible as soon as the
   node has synced.
2. The crate does not depend on `ochna-server` and holds **no authorisation logic**. It talks to a
   `Backend` trait implemented by the server on top of the same `Enforcer` REST uses. Errors are
   converted by round-tripping REST's own error rendering, so a failure has the same `code` and
   status in both protocols by construction (GraphQL: `extensions.code`, `extensions.status`).
3. The adapter is mounted at `POST /graphql` and authenticates with the `Auth` extractor REST uses;
   an invalid credential is `401`, never anonymous.
4. **Relations** are loaded with a per-request batching dataloader: one read per relation field per
   request, through the enforcer with the caller's permission on the related collection. Because the
   schema registry has no relation concept yet, relations are derived from the naming convention
   `<collection>_id` (uuid) and can be switched off.
5. **Limits** are checked on the parsed document before execution: depth, complexity (fields times
   list limits) and expanded size, with memoised fragment expansion. Introspection is gated: by default
   only callers who may read `GET /schema` (app access) may use it.
6. A **parity helper** (`ochna_graphql::parity`) renders one logical operation for REST and for GraphQL,
   runs both through a `Transport`, and compares normalised outcomes; the future `conformance/` suite
   uses it.

## Consequences

- Permissions stay audited in one place; the GraphQL tests include the permission matrix compared
  against REST through the parity helper.
- A new collection or field is available without a restart or a code change, on every node after sync.
- N+1 is avoided without a join planner: relation loading costs one extra batched read per relation
  field. Relation reads use the ordinary list path, so they are as permission-correct as REST reads, at
  the cost of not being a single SQL join.
- Relations by convention are a stop-gap: when the registry gets real relations, the derivation is
  replaced by the registry's (names may change; the option to disable derivation exists meanwhile).
- All fields except system columns are nullable and create inputs have no required fields, because a
  role may hide any field and presets may supply values; `missing_field` is reported by validation, so
  the schema is less self-documenting than a hand-written one.
- The engine's own recursion check runs before extension hooks and is exponential on fragment bombs,
  so the adapter parses first and checks the document itself; we depend on async-graphql accepting a
  pre-parsed query.
- `async-graphql` brings a transitive dependency licensed BSD-2-Clause (`Inflector`, via
  `async-graphql-derive`), which the repository's `deny.toml` does not yet allow; see the follow-up below.
- Mutations in one operation are not one transaction (GraphQL runs root mutation fields serially);
  bulk mutations are all-or-nothing.

## Alternatives considered

- **Static schema generated at build time:** impossible; collections are runtime data.
- **Join-based relation planning in the IR:** the right long-term answer, but it needs relations in
  the registry and IR support; the dataloader works with what exists and never bypasses the enforcer.
- **A GraphQL-specific authorisation layer or directives:** would duplicate the policy engine, which
  is what ADR-003 exists to prevent.
- **Using `async-graphql`'s built-in depth/complexity extensions:** the depth check runs before
  extensions and is not bounded on fragment spreads; the complexity extension does not know the
  limit-times-items rule of our pages.
- **Juniper or a hand-written executor:** no mature dynamic-schema support (Juniper), or too much
  protocol surface to own (hand-written).
