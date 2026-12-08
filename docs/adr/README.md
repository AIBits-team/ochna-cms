# Architecture Decision Records

ADRs capture significant architectural decisions: the context, the decision, and its
consequences. They are numbered, short, and immutable once accepted; a later ADR
supersedes an earlier one rather than rewriting it.

| ADR | Title | Status |
| --- | ----- | ------ |
| [001](001-storage-modes.md) | Storage modes: typed tables, Flex EAV, hybrid | Proposed |
| [002](002-schema-registry-and-snapshots.md) | Schema registry as source of truth, immutable snapshots | Proposed |
| [003](003-operation-ir-and-protocol-adapters.md) | Canonical Operation IR, protocol adapters, single enforcement point | Proposed |
| [004](004-single-binary-service-roles.md) | One binary with service roles | Proposed |
| [005](005-svelte-spa-admin.md) | Svelte 5 + SvelteKit static SPA admin embedded in the binary | Proposed |
| [006](006-graphql-adapter.md) | GraphQL adapter on a dynamic schema | Proposed |
| [007](007-soap-adapter.md) | SOAP adapter: generated document/literal WSDL, Bearer authentication | Proposed |
| [008](008-flex-eav-service.md) | Flex service: EAV storage engine, JSONB projection, socket connectivity | Proposed |
| [009](009-revisions-and-activity-log.md) | Revisions and the append-only activity log | Proposed |
| [010](010-agent-principals.md) | Agents as principals with an owner, a permission cap and an autonomy level | Proposed |
| [011](011-mcp-server.md) | MCP server for agents: read tools over Streamable HTTP, schema annotations | Proposed |
| [012](012-change-sets.md) | Change sets: every agent write is planned, decided, applied in one transaction and undoable | Proposed |
| [013](013-content-workflow.md) | Content workflow: opt-in draft/publish status, a `publish` permission and scheduled publishing | Proposed |
| [014](014-omni-publishing.md) | Omnichannel publishing: channels, posts, deliveries, at-least-once with idempotency | Proposed |
| [015](015-change-set-approvers-and-agent-budgets.md) | Change set approvers who are not administrators, and enforced agent budgets | Proposed |
| [016](016-resilience.md) | Resilience: schema freshness lease, readiness semantics, 503 for an unavailable database, flex isolation, request timeout | Proposed |
| [017](017-content-versions.md) | Content versions: a pending draft version of a published item, saved, published, scheduled and discarded with an optimistic check | Proposed |
| [018](018-flex-unique-promotion-and-relations.md) | Flex gaps closed: unique attributes (partial indexes), promotion of a flex collection to typed, relations across stores with REST `expand`; hybrid as a design | Proposed |

Start a new ADR by copying [template.md](template.md) to the next free number. See
[CONTRIBUTING.md](../../CONTRIBUTING.md#adr-and-rfc-process) for the process.
