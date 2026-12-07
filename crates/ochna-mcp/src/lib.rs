//! The MCP (Model Context Protocol) adapter of Ochna (ADR-003, ADR-011).
//!
//! External AI agents (Claude Code, Claude Desktop, Cursor, ...) connect to
//! `/mcp` over Streamable HTTP and get read-only tools and resources over
//! the content model, plus `propose_changes` to submit change sets. Like the GraphQL and SOAP adapters this crate is thin:
//! it translates MCP calls into reads through the [`Backend`] trait, which
//! `ochna-server` implements on top of its `Enforcer` (the single enforcement
//! point), and renders the results as JSON. It performs no authorisation.
//!
//! * [`OchnaMcp`]: the rmcp `ServerHandler` (tools, resources).
//! * [`streamable_http_service`]: the stateless Streamable HTTP service.
//! * [`Backend`]: the seam to the enforcement point.
//! * [`McpOptions`]: anonymous access, `Host` allow-list, result size limits.
//!
//! There are no direct writes: agents propose changes through change sets
//! (`propose_changes`, `get_change_set`, `list_change_sets`; ADR-012), which
//! the backend plans, decides and applies only when the decision allows.

pub mod backend;
pub mod describe;
pub mod options;
pub mod server;
pub mod shape;
pub mod tools;

pub use backend::{Backend, ReadParams, ToolError};
pub use options::McpOptions;
pub use server::{INSTRUCTIONS, OchnaMcp, streamable_http_service};

/// The newest MCP protocol revision this server implements. Older revisions
/// (down to 2024-11-05, with the `initialize` handshake) are negotiated too.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

/// Re-exported so the host and tests need not depend on `rmcp` directly.
pub use rmcp;
