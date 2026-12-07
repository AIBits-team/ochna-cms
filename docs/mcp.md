# MCP server

Ochna serves the [Model Context Protocol](https://modelcontextprotocol.io) at `/mcp`, so AI agents such as Claude Code,
Claude Desktop and Cursor can explore and query your content model. It is **read-only**: an agent can describe the schema
and read items, never change them. Agent writes will arrive as change sets that a person can review and undo (see
[ADR-011](adr/011-mcp-server.md)).

- Transport: **Streamable HTTP**, stateless (no sessions), JSON responses. Built on the official Rust SDK `rmcp`.
- Protocol revisions: `2026-07-28` (newest, stateless discovery) and `2025-11-25` / older clients that start with
  `initialize`.
- Authentication: the same bearer credentials as the REST API (an API token or a JWT access token). No credential is
  `401` unless anonymous access is turned on.
- Permissions: exactly those of the credential, through the same enforcement point as REST. An agent sees only the
  collections and fields its role may read, and only the rows its row filter allows.

## Get a token

Create an API token for the user (or, later, the agent account) whose permissions the agent should have. Prefer a
dedicated user with a read-only role over your administrator account.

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

All tools are annotated `readOnlyHint: true`. Results are JSON in `structuredContent` (and the same JSON as text). A tool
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

## What is not there yet

- Writes. `propose_changes` will create a change set (risk class, preview, undo) once change sets exist; it will never
  write directly. Destructive steps and permission changes will always wait for a person.
- Server-initiated notifications (`list_changed`, subscriptions): the server is stateless; clients re-list.
- OAuth discovery for MCP clients: use a bearer token.
