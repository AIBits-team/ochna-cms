# Roadmap

> Status: Phase 0 done, Phase 1 in progress (see below). Timelines are targets, not commitments, counted in months from
> project start. Each phase ends with an **exit gate**: a concrete, demonstrable
> criterion that must hold before the phase is considered complete.

| Phase | Name | Months | Exit gate |
| ----- | ---- | ------ | --------- |
| 0 | Foundations | 0-1 | A collection created on one node is live on a second node in under 1 second |
| 1 | Core MVP | 1-3 | Install to working API in 15 minutes, and permission matrix tests pass |
| 2 | Mesh API and Flex | 3-5 | Three protocols agree on a conformance suite |
| 2.5 | Agent foundations | - | Claude Code adds a collection via MCP, a person approves, and undo restores the schema (**met**: `crates/ochna-server/tests/phase25_exit_gate.rs`) |
| 3 | Content, publishing, AI panel | 5-8 | Chaos test passes; a three-platform post is published; a non-developer adds a field via the agent panel |
| 4 | Ecosystem and 1.0 | 8-12 | A third-party WASM plugin runs; load test passes; security audit completed |

## Phase 0 - Foundations (months 0-1) - done

Repository, tooling and CI; the schema registry, `SchemaSnapshot` and invalidation
mechanism (ADR-002); transactional DDL for typed tables (ADR-001); local development
infrastructure.

**Exit gate:** a collection created on one node is live on a second node in under one
second. **Met**: `crates/ochna-server/tests/multi_node.rs` asserts it (plus the polling
fallback and serialised concurrent changes).

## Phase 1 - Core MVP (months 1-3) - in progress

Typed-table collections with CRUD, the Operation IR and enforcement point (ADR-003) with
the first adapter(s), authentication and permissions, the admin SPA basics (ADR-005),
and the all-in-one binary (ADR-004).

**Exit gate:** a new user can go from install to a working API in 15 minutes, and the
permission matrix tests pass.

Where it stands:

| Item | State |
| ---- | ----- |
| Typed collections: create, add/rename/retype/drop fields with dry run and confirmation, items CRUD, bulk update and delete, filter language, sort, paging, `total_count` | Done (REST) |
| Operation IR, filter compiler and the single enforcement point (ADR-003) | Done |
| REST adapter, error envelope, live `/openapi.json` | Done |
| Authentication: login, rotating refresh tokens, API tokens, login throttling, first-administrator bootstrap | Done |
| Roles and permissions (fields, row filter, validation, presets, Public role) | Done; the permission tests in `crates/ochna-server/tests/permissions.rs` and `ochna-auth` pass |
| Admin SPA v1: sign in, content browser and editor, collection builder, roles and permission matrix, users, API tokens; in-memory mock mode | Done as a separate static site; there is a headless-browser smoke test against the mock |
| JavaScript SDK (`@ochna/client`) with type generation | Done (not published; builds from `sdks/js`) |
| Local development: docker compose, no-Docker PostgreSQL script, `just` recipes, container image, CI (rustfmt, clippy, nextest on PostgreSQL 16, cargo-deny incl. licences, admin checks and build, image build) | Done; the image has not been built by a person yet |
| Quickstart and configuration docs ([quickstart.md](quickstart.md), [configuration.md](configuration.md)) | Done |
| All-in-one binary that also serves the admin (ADR-005 embedding) | **Not done**: the admin is hosted separately |
| Service roles (ADR-004) | **Not done**: one all-in-one process; NATS and Valkey are unused |
| The 15-minute install gate | **Not measured**: the quickstart exists and every step was run, but nobody has timed a newcomer. Building the server from source takes a few minutes the first time |
| Release artifacts (prebuilt binaries, published image, npm package) | **Not done**: no releases exist |

Known gaps inside Phase 1: no
relations between collections, the login throttle is per node, and the ADRs are still
`Proposed`.

## Phase 2 - Mesh API and Flex (months 3-5)

The remaining protocol adapters (GraphQL and SOAP; REST already exists from Phase 1), the `conformance/` suite, and the
Flex (EAV) service with hybrid collections (ADR-001; hybrid is designed in ADR-018, not built).

**Exit gate:** the three protocols agree on a conformance suite. **Met** by `conformance/` (`just conformance`): every scenario of
the suite (lists with every filter operator, sorting, paging and counts; get; create, update and delete, single and bulk; errors;
permissions for the administrator, field-restricted, row-filtered and preset roles, the Public role and API tokens; live schema
changes) runs through REST, GraphQL and SOAP 1.1/1.2 against an in-process node and PostgreSQL, and the normalised outcomes and database
post-states must agree. The by-design differences are declared per step and listed in `conformance/REPORT.md`.

Flex foundation (done) and flex collections in the server (done, [flex.md](flex.md)): `crates/ochna-flex` is the EAV storage engine of [ADR-008](adr/008-flex-eav-service.md) in its own
database, with a versioned attribute registry, typed value tables, a JSONB projection, the filter language, sort, paging and
`total_count` compiled onto EAV with the same `Scope` semantics as typed collections, Unix socket or TCP connectivity, tests against
PostgreSQL and a benchmark; collections have a `mode` (`typed` | `flex`) and flex collections are served through REST, GraphQL, SOAP and
OpenAPI with the same permission semantics. Gaps closed afterwards ([ADR-018](adr/018-flex-unique-promotion-and-relations.md)): **unique** flex attributes (partial unique indexes, `409` like typed, concurrency-tested), **promotion** of a whole flex collection to typed (`PATCH mode: typed`, class `rewrite`, one registry transaction with the flex side locked across the commit, tested with failures, racing writers, a second node and an unreachable flex database), and **relations** between flex and typed collections by the GraphQL naming convention plus REST `?expand=`, with conformance scenarios for flex on REST, GraphQL and SOAP 1.1/1.2. **Not done:** hybrid collections (design only), typed to flex, promoting a single attribute, online promotion of huge collections, foreign-key integrity, SOAP relation traversal, filters across relations, nested expand, an admin screen for the mode, entity change events and the gRPC `ochna.flex.v1` service.

## Phase 2.5 - Agent foundations

Groundwork for agents working on the content model: agents never write directly; every agent write becomes a change set
(risk class from the schema planner, preview, stored inverse, one-click undo), and destructive steps and permission
changes always need a person.

| Item | State |
| ---- | ----- |
| Revisions and activity log (`ochna-audit`, [ADR-009](adr/009-revisions-and-activity-log.md)) | Done: `crates/ochna-audit`, append-only activity log and per-item revisions recorded in the write's transaction for every protocol and every schema change, `/activity` and revision routes; change set writes, schema changes and lifecycle steps (`change_set.propose/approve/reject/apply/undo`) carry the change set id. |
| Agent accounts with autonomy levels (`ochna-auth`, [ADR-010](adr/010-agent-principals.md)) | Done: agents in `ochna-auth` with an owner, an optional cap role (effective permissions are owner role intersected with the cap), an autonomy level (`suggest` < `draft` < `edit` < `publish`), pause/resume and short-lived `ochna_agt_` tokens; admin REST endpoints and an Agents page in the admin. Budgets are stored but not enforced yet. |
| MCP server with read tools and schema annotations (`ochna-mcp`, [ADR-011](adr/011-mcp-server.md), [mcp.md](mcp.md)) | Done: stateless Streamable HTTP at `/mcp`, read-only tools and resources through the enforcement point, `description` / `agent_hint` annotations, and `propose_changes` / `get_change_set` / `list_change_sets` over change sets |
| Change sets: plan, decide by autonomy level, apply in one transaction, undo ([ADR-012](adr/012-change-sets.md), [change-sets.md](change-sets.md)) | Done (`ochna-changeset`, `/change-sets`): agent authors decided by their account's autonomy level, re-checked at apply time; applying permission operations is a follow-up; publish operations apply since [ADR-013](adr/013-content-workflow.md) |

**Exit gate:** Claude Code adds a collection via MCP, a person approves, and undo restores the schema. **Met** by
`crates/ochna-server/tests/phase25_exit_gate.rs`: an agent token calls `propose_changes` over `/mcp` to create a collection; the
change set waits (`needs_approval`); an administrator approves it over REST; the collection serves REST and shows in MCP
`describe_schema`; `/activity?change_set=<id>` lists the `schema.apply` with the agent as actor acting for its owner; undo drops
the collection again (REST 404). The same file covers the autonomy rules around it: an `edit` agent's instant schema step
auto-applies, a destructive step always waits, a non-administrator agent's schema change needs a human administrator, and a
paused agent can neither propose nor have its pending sets applied.

## Phase 3 - Content, publishing, AI panel (months 5-8)

Content workflows and publishing, an AI/agent panel in the admin, and resilience work. Four work streams, each with its own
branch and pull request:

| Stream | Scope | State |
| ------ | ----- | ----- |
| Content workflows | Draft / published states for items, scheduled publish and unpublish, publish permission and approval, revisions integrated with the workflow (ADR-009). Closes the "drafts" and "publish operations" follow-ups of Phase 2.5. | Core done and on main ([ADR-013](adr/013-content-workflow.md), [content-workflow.md](content-workflow.md)): opt-in `draft_publish`, default visibility, `publish` permission, REST + GraphQL + SOAP, scheduler (SKIP LOCKED), revisions and activity, agent autonomy and change-set publish, flex (not scheduling), conformance scenarios. Content versions of published items are built on the branch `core-versions` ([ADR-017](adr/017-content-versions.md)): editing a published item saves a pending draft version that readers never see, with REST/GraphQL/SOAP surface, optimistic `version_conflict`, scheduling of the pending version, schema-change handling, revisions and conformance scenarios; typed collections only. Not done: versions for flex collections, draft-mode `filter`/`sort` on draft values, an MCP tool for drafts, people's approval flow, admin UI. |
| Omni publishing | `ochna-omni` ([ADR-014](adr/014-omni-publishing.md), [omni.md](omni.md)): channel adapter trait, post scheduler with idempotency and rate limits, token vault, approvals; adapters for **Telegram**, **Facebook Page** and **Mastodon**. | Done against local servers that implement each platform's documented contract (CI): `crates/ochna-server/tests/omni.rs` runs the exit-gate scenario over REST (a person approves a scheduled post, the background worker delivers once to all three mocks, also with an injected 429 and lost answers after the platform accepted the post, and with two nodes), and `crates/ochna-omni/tests/engine.rs` covers crash/timeout/5xx/429 fault injection, approval-before-delivery, claim exclusivity and the encrypted token vault. **Not run against the real platforms**: the manual run with real accounts ([omni-runbook.md](omni-runbook.md)) is open. No admin screens yet (needs listed in omni.md); Telegram cannot prevent a duplicate after a lost answer (fails as `outcome_unknown` for a person to resolve). |
| Agent panel and review | Change-set review screen and agent panel in the admin; approval by people who are not administrators; agent budgets enforced. Closes the Phase 2.5 follow-ups. | **Built, exit gate 3 automated** (merged). Done: designated approvers by risk class and enforced daily budgets (ADR-015); the review screens (list with filters, plain-language summary, risk class, approve / reject / undo from the same screen); the agent panel with a scripted agent (no model) that proposes through the real `/mcp`; mock-mode support; `admin/e2e/gate3.mjs`, run in mock mode and against a real server and PostgreSQL (REST, GraphQL, SOAP and the content form agree before and after the undo); the manual run with Claude Code in `docs/mcp.md`. **Not done:** the manual run with a live Claude Code was not performed (no model here); `McpHttpRunner` (the model-driven runner) is a skeleton with unit tests only and has never talked to a live model; `max_tokens_per_day` is stored, not enforced; the review screen polls every 3 s rather than receiving pushes; admin screens for the content workflow (`docs/content-workflow.md` on `phase-3-content`) are not built: draft / published status column and filter, publish / unpublish / schedule actions and the `publish` permission in the permission matrix, the "turn the workflow on" switch in the collection builder (a `rewrite` plan that needs `confirm`), and the `workflow_not_enabled` / `invalid_state` error messages. |
| Resilience | A chaos harness (multi-node, fault injection) with the scenarios and pass criteria below, run nightly in CI. | Built and on main (`crates/ochna-chaos`, [ADR-016](adr/016-resilience.md), [resilience.md](resilience.md)): three real server processes, two PostgreSQL instances, REST/GraphQL/SOAP load with an acknowledged-write ledger, faults (a) to (e) plus SIGTERM, the gate's criteria as checks. The full scenario (10 s freeze, long PostgreSQL outages, random fault sequence) passed on 5 seeds run locally, and a negative control with the schema lease switched off fails as it should. The server fixes it drove are in: schema freshness lease, `/ready` that never answers 200 from a stale node, 503 for an unavailable database, Flex isolation and fail-fast, request timeout, shutdown grace. The nightly CI job (`nightly.yml`) is written but has not run on GitHub runners yet. Not covered: PostgreSQL failover, half-open network partitions, retries with idempotency keys (the API has none), more than three nodes (see "Known limits" in resilience.md). |

**Exit gate** (all three must hold):

1. **Chaos test passes.** An automated harness runs three server nodes against one PostgreSQL (plus the Flex database) under a
   mixed load: reads, writes and schema changes over REST, GraphQL and SOAP, with a client that records every write the
   server acknowledged. It injects, one at a time and then in a random sequence: (a) `kill -9` of a node, (b) a PostgreSQL
   restart (all connections dropped), (c) a node frozen for 10 seconds (`SIGSTOP`/`SIGCONT`), (d) a schema change
   issued while another node is down, which then rejoins, (e) the Flex database unavailable. Pass criteria:
   - no acknowledged write is lost and no row is corrupted (the recorded writes are compared with the database afterwards);
   - the registry and the physical tables never disagree, and no half-applied schema change is visible;
   - during (c) and (e), requests to unaffected collections on the other nodes keep succeeding (at most 1 % errors);
   - within 5 seconds of recovery all nodes serve the same schema version and `/ready` is green again;
   - a failed node never serves stale schema after it rejoins.
2. **A post is published to three platforms: Telegram, Facebook Page and Mastodon.** One scheduled post, approved by a
   person, is delivered once to each platform (retries never duplicate it; a platform outage only delays that platform) and its
   result is recorded. CI proves this against local servers that implement each platform's real API contract; a runbook
   (`docs/omni-runbook.md`) describes the manual run with real accounts, which needs credentials the project owner supplies.
3. **A non-developer adds a field through the agent panel.** Acceptance procedure: a person with an Editor role, no
   administrator rights and no command line, opens the agent panel in the admin and asks for a new text field on an existing
   collection; the agent proposes it through MCP as a change set; the review screen shows a plain-language summary and
   the risk class; a designated approver (not necessarily an administrator) approves it in the screen; the field then
   appears in the content form and in REST, GraphQL and SOAP, without restarting anything; undo from the same screen removes it
   again. Automated as a browser end-to-end test with a scripted agent (no live model in CI); the manual run with Claude
   Code over MCP is described in `docs/mcp.md`.

## Phase 4 - Ecosystem and 1.0 (months 8-12)

Plugin system (WASM), more SDKs (the JavaScript one already exists), split deployment behind the gateway (ADR-004), hardening and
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
