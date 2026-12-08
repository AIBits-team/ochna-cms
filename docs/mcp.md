# MCP server

Ochna serves the [Model Context Protocol](https://modelcontextprotocol.io) at `/mcp`, so AI agents such as Claude Code,
Claude Desktop and Cursor can explore and query your content model, and propose changes. Reading is read-only; an agent
never writes directly: `propose_changes` submits a [change set](change-sets.md) that Ochna plans, decides by the agent's
autonomy level and applies only when that decision allows it, otherwise a person approves it (see
[ADR-011](adr/011-mcp-server.md) and [ADR-012](adr/012-change-sets.md)).

- Transport: **Streamable HTTP**, stateless (no sessions), JSON responses. Built on the official Rust SDK `rmcp`.
- Protocol revisions: `2026-07-28` (newest, stateless discovery) and `2025-11-25` / older clients that start with
  `initialize`.
- Authentication: the same bearer credentials as the REST API (an agent token `ochna_agt_...`, an API token or a JWT
  access token). No credential is `401` unless anonymous access is turned on; a paused agent is `403`.
- Permissions: exactly those of the credential, through the same enforcement point as REST. An agent sees only the
  collections and fields its role may read, and only the rows its row filter allows.

## Get a token

Prefer an **agent account** (ADR-010, `POST /agents`, then `POST /agents/{id}/tokens`): its permissions are its owner's
role intersected with its cap role, and its autonomy level decides which proposed changes apply without a person. An API
token of a user works too (its proposals always wait for a person). Prefer a dedicated user with a read-only role over
your administrator account.

```sh
API=http://localhost:8080
TOKEN=$(curl -s $API/auth/login -H 'content-type: application/json' \
  -d '{"email":"admin@example.com","password":"change-me-please-123"}' | jq -r .data.access_token)
curl -s -X POST $API/tokens -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"name":"claude"}' | jq -r .data.token
```

The token (`ochna_pat_...`) is shown only once. Revoke it with `DELETE /tokens/{id}`.

## Connect a client

### Claude Code

```sh
claude mcp add --transport http ochna http://localhost:8080/mcp --header "Authorization: Bearer <token>"
```

Then ask for example "Using ochna, which collections exist and what are the five most viewed articles?". `claude mcp list`
shows the connection; `/mcp` inside Claude Code shows its tools.

### Claude Desktop

Add a custom connector (Settings > Connectors > Add custom connector) with the URL of your server's `/mcp`. Connectors
added there are reached from Anthropic's cloud, so the server must be reachable over the internet with HTTPS; for a local
server, use a local bridge in `claude_desktop_config.json` instead:

```json
{
  "mcpServers": {
    "ochna": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "http://localhost:8080/mcp", "--header", "Authorization: Bearer ${OCHNA_TOKEN}"],
      "env": { "OCHNA_TOKEN": "<token>" }
    }
  }
}
```

Restart Claude Desktop after editing the file.

### Cursor

In `~/.cursor/mcp.json` (all projects) or `.cursor/mcp.json` (one project):

```json
{
  "mcpServers": {
    "ochna": {
      "url": "http://localhost:8080/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

Do not commit a file that contains a token.

### Any other client

Point it at `http://<host>:<port>/mcp` with the transport "Streamable HTTP" (sometimes called "HTTP") and the header
`Authorization: Bearer <token>`.

## Tools

All tools but `propose_changes` are annotated `readOnlyHint: true`; `propose_changes` is `readOnlyHint: false`,
`destructiveHint: false` (it never applies anything the change set decision does not allow). Results are JSON in
`structuredContent` (and the same JSON as text). A tool
that fails returns `isError: true` with `{"error": {"code", "message", "status", "details?"}}`: the same code and status
the REST API would answer, so `forbidden`, `not_found`, `invalid_filter`, `unknown_field` and so on mean what they mean in
[api-phase0.md](api-phase0.md).

| Tool | Arguments | Returns |
| ---- | --------- | ------- |
| `describe_schema` | none | The collections the caller may read, with their readable fields, types and annotations. |
| `describe_collection` | `collection` | One collection: fields (system fields included), types, nullability, `description`, `agent_hint`, and the filter operators each field accepts. |
| `search_items` | `collection`, `filter?` (REST filter JSON), `fields?` (list), `sort?` (list, `-` prefix for descending), `limit?` (1 to 100, default 20), `page?` (from 1) | `{items, returned, total_count, has_more, page, limit}`. |
| `get_item` | `collection`, `id`, `fields?` | `{item}`; `not_found` if it does not exist or the caller's row filter hides it. |
| `count_items` | `collection`, `filter?` | `{count}`. |
| `propose_changes` | `title`, `reason?`, `ops` (change set operations, [change-sets.md](change-sets.md#operations)) | `{id, status, risk, applied, decision, next_step, plan, change_set}`; `plan.ops[]` has per operation `class`, `affected_rows`, `permission` (`allowed`, `reason`, `needs_approver`), `error`, `warnings`, `reversible` and the planner steps (without SQL). |
| `get_change_set` | `id` | One change set the caller may see (their own, or any for administrators and designated approvers): `{change_set, decision, plan, next_step}`; `not_found` otherwise. |
| `list_change_sets` | `status?` (`proposed`, `applied`, `rejected`, `failed`, `undone`), `limit?` (1 to 100, default 20) | The caller's change sets, newest first (for a person: also their agents'; administrators and designated approvers, [ADR-015](adr/015-change-set-approvers-and-agent-budgets.md), see all). |

The filter is the REST filter language, for example `{"_and": [{"status": {"_eq": "published"}}, {"views": {"_gte":
10}}]}`. `describe_collection` lists the operators per field.

### Resources

`ochna://collections/{name}`: the `describe_collection` JSON of a collection. `resources/list` lists one per collection
the caller may read; `resources/templates/list` gives the template.

### Size limits

One result is at most `OCHNA_MCP_MAX_RESULT_BYTES` (64 KiB). In `search_items` long text values are cut to
`OCHNA_MCP_MAX_VALUE_CHARS` (4000 characters) and items that do not fit are left off the end of the page. A cut result has
`"truncated": true` and `notes` saying what to do (ask for fewer fields, a smaller page, or read one item with
`get_item`).

## Schema annotations

Collections and fields can carry two optional plain-text notes for people and agents:

- `description`: what the collection or field holds.
- `agent_hint`: guidance for AI agents, for example "Titles are under 60 characters" or "Never invent authors".

Set them in the admin collection builder, or through the schema API:

```sh
curl -s -X PATCH $API/schema/collections/article -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"description":"Blog articles","agent_hint":"Never invent authors."}'
curl -s -X PATCH $API/schema/collections/article/fields/title -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"agent_hint":"Under 60 characters"}'
```

`null` or `""` clears a note; each is at most 2000 characters. Changing annotations is always an `instant` change with no
SQL. They show up in `GET /schema`, in OpenAPI (`description`, `x-agent-hint`) and in the `describe_*` tools.

Annotations and item values are presented to agents as data, not instructions. Keep secrets out of them: everyone who may
read the collection can read its annotations.

## Configuration

| Variable | Default | Meaning |
| -------- | ------- | ------- |
| `OCHNA_MCP_ENABLED` | `true` | `false` removes `/mcp`. |
| `OCHNA_MCP_ALLOW_ANONYMOUS` | `false` | `true` serves requests without a credential with the Public role's permissions. |
| `OCHNA_MCP_ALLOWED_HOSTS` | empty | Comma-separated accepted `Host` values (DNS-rebinding protection). |
| `OCHNA_MCP_MAX_RESULT_BYTES` | `65536` | Most bytes of one tool result. |
| `OCHNA_MCP_MAX_VALUE_CHARS` | `4000` | Longest string value in a `search_items` result. |

Details in [configuration.md](configuration.md#mcp-server).

## Try it with curl

```sh
curl -s $API/mcp -H "authorization: Bearer $OCHNA_TOKEN" \
  -H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
  -H 'mcp-protocol-version: 2025-11-25' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"count_items","arguments":{"collection":"article"}}}' \
  | jq -c .result.structuredContent
```

```json
{"collection":"article","count":3}
```

Without the `authorization` header the answer is `401` with `WWW-Authenticate: Bearer realm="ochna"`.

### Proposing changes

`propose_changes` is `POST /change-sets` for agents. The author is the caller: an agent (with its autonomy level, acting
for its owner) or, for any other credential, a person, whose sets always wait for an explicit approve. The result says
what happened:

- `auto_apply` and `applied: true`: within the agent's level (for example an `edit` agent adding a nullable field); the
  change is live and a person can undo it.
- `needs_approval`, `status: proposed`: a person approves it with `POST /change-sets/{id}/approve` (or rejects it).
  Destructive steps (drops, item deletes), permission changes and `rewrite` schema steps always end here, and so do
  schema operations of an agent that is not an administrator.
- `refused`, `status: rejected`: an operation is not permitted or fails in the dry run; nothing changed.

The tool description tells the model these rules, and to report a change as done only when `applied` is `true`.

```json
{"name": "propose_changes", "arguments": {
  "title": "Add a products collection", "reason": "The shop needs a catalogue",
  "ops": [{"kind": "schema", "action": "create_collection", "name": "products",
           "fields": [{"name": "name", "type": "string", "nullable": false}, {"name": "price", "type": "decimal"}]}]}}
```

## Agent budgets

An agent can have daily budgets (UTC day, reset at 00:00 UTC; [ADR-015](adr/015-change-set-approvers-and-agent-budgets.md)):

| Field of the agent | Counted | Enforced |
| ------------------ | ------- | -------- |
| `max_runs_per_day` | change set proposals (`propose_changes`, `POST /change-sets`, an undo by the agent); refused ones count | yes |
| `max_tool_calls_per_day` | MCP `tools/call` requests of any tool | yes |
| `max_tokens_per_day` | model tokens | no (Ochna cannot see them; stored only) |

`null` is unlimited, `0` refuses everything. A spent budget answers `429 agent_budget_exceeded` over REST and the same
error as a tool result (`isError`, `error.status` 429) over MCP, with `details: {budget, limit, used, resets_at,
retry_after}`; an agent should stop and tell the user. The first refusal of a day (and every 100th) is in the activity
log as `agent.budget_exceeded`. Counters are atomic in PostgreSQL, so the limit is exact across nodes. Today's usage is in
`GET /agents` and `GET /agents/{id}` (`usage`) for administrators and in `GET /agents/mine` for the owner.

## Manual run with Claude Code

An end-to-end walkthrough of the Phase 3 exit gate with a real agent. Not automated (it needs a live model); the CI test
for the same flow uses a scripted agent.

1. **Prepare people.** As an administrator, give someone the *reviewer* ability (admin app > Roles > `Approve change sets`
   = `instant` or higher, or `PATCH /roles/{id}` with `{"approve_change_sets": "instant"}`) and create the Editor who will
   talk to the agent. Keep the two different people: an approver cannot approve their own agent's changes.
2. **Create the agent** (admin app > Agents, or `POST /agents`): owner = the Editor, `autonomy_level` `draft` or `edit`,
   optionally a cap role and budgets (`max_runs_per_day`, `max_tool_calls_per_day`).
3. **Mint a token:** `curl -X POST $API/agents/$AGENT_ID/tokens -H "authorization: Bearer $ADMIN_TOKEN" -H 'content-type:
   application/json' -d '{"name":"claude-code"}'`; copy `data.token` (`ochna_agt_...`, shown once, 24 hours by default).
4. **Connect Claude Code:**
   ```sh
   claude mcp add --transport http ochna $API/mcp --header "Authorization: Bearer $AGENT_TOKEN"
   claude mcp list        # ochna should be connected; /mcp inside Claude Code lists the tools
   ```
5. **Ask for the change**, for example: "Using ochna, add a text field `subtitle` to the `article` collection. Propose it
   as a change set and tell me its id." Claude Code calls `describe_schema` / `describe_collection`, then
   `propose_changes`; the answer has `status: proposed` and the risk class `instant`. The agent must not claim the field
   exists: only `applied: true` means it is live.
6. **Review in the admin app** (signed in as the approver): Change sets > open the set, read the plain-language summary,
   check the schema preview, **Approve**. The field is then in the content form and in REST/GraphQL/SOAP with no restart.
   Ask Claude Code `get_change_set` to confirm `status: applied`.
7. **Undo** from the same screen (the *Undo* button; dropping the field needs an administrator or a `destructive`
   approver).

The admin app's Agent panel (Agent panel in the menu) offers the same conversation without a terminal: it shows your
agents and budgets, sends the request through a pluggable runner and links the resulting change set to the review screen
(see [admin/README.md](../admin/README.md#agent-panel)).

## What is not there yet

- Server-initiated notifications (`list_changed`, subscriptions): the server is stateless; clients re-list.
- OAuth discovery for MCP clients: use a bearer token.
