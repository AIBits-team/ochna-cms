# ochna-mcp

The MCP (Model Context Protocol) adapter of Ochna CMS ([ADR-011](../../docs/adr/011-mcp-server.md), user guide in
[docs/mcp.md](../../docs/mcp.md)). `ochna-server` mounts it at `/mcp`.

- Built on the official Rust SDK [`rmcp`](https://crates.io/crates/rmcp) 3.x: Streamable HTTP, **stateless**
  (`NeverSessionManager`, JSON responses), protocol revision `2026-07-28` plus `initialize`-based older revisions.
- **Read-only** tools: `describe_schema`, `describe_collection`, `search_items`, `get_item`, `count_items`; resources
  `ochna://collections/{name}`. Structured JSON results with size limits.
- **No authorisation here.** The host authenticates the request, puts the caller's `ochna_auth::Accountability` into the
  request extensions, and implements [`Backend`](src/backend.rs) on top of its enforcement point. Every read and every
  "what may this caller see" question goes through it.

## Layout

| File | What |
| ---- | ---- |
| `src/server.rs` | `OchnaMcp` (the rmcp `ServerHandler`), tool dispatch, result limits, `streamable_http_service`. |
| `src/tools.rs` | Tool definitions (JSON Schemas, annotations) and argument parsing. |
| `src/describe.rs` | Rendering of collections and fields as the caller may see them; resource URIs. |
| `src/backend.rs` | The `Backend` trait (the seam to the enforcement point), `ReadParams`, `ToolError`. |
| `src/shape.rs` | Cutting long strings and fitting items into a byte budget. |
| `src/options.rs` | `McpOptions` from `OCHNA_MCP_*`. |

## Use

```rust,ignore
let backend: Arc<dyn ochna_mcp::Backend> = Arc::new(MyBackend::new(/* enforcement point */));
let service = ochna_mcp::streamable_http_service(backend, ochna_mcp::McpOptions::from_env()?);
let app = axum::Router::new()
    .route_service("/mcp", service)
    .layer(/* authenticate, insert Accountability into extensions */);
```

## Adding a tool

Add the definition in `tools.rs::list` (with `read_only(...)` annotations unless it is the future `propose_changes`),
its argument struct, a branch in `OchnaMcp::run_tool`, and a method on `Backend` if it needs something new from the
server. Never call the database or decide permissions in this crate.

## Tests

Unit tests: `cargo test -p ochna-mcp`. The HTTP tests against PostgreSQL (tool listing, every tool, permission parity
with REST, authentication, annotations) are in `crates/ochna-server/tests/mcp.rs`.
