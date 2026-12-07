//! `/mcp`: the MCP server (Streamable HTTP) mounted into the server.
//!
//! This file only connects `ochna-mcp` to the server: it authenticates the
//! request exactly as REST does (the same bearer credentials: JWT access
//! tokens and API tokens; any future kind of `Accountability` works as long
//! as `extract::authenticate` produces it), refuses callers without a
//! credential unless `OCHNA_MCP_ALLOW_ANONYMOUS` is set, and implements the
//! adapter's [`Backend`] on top of the [`Enforcer`] (the single enforcement
//! point). No permission logic lives here or in the adapter.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use ochna_auth::Accountability;
use ochna_mcp::{Backend, McpOptions, ReadParams as McpReadParams, ToolError};
use ochna_query::Output;
use ochna_schema::{SchemaService, SchemaSnapshot};
use serde_json::Value;

use crate::{
    enforce::{Enforcer, ReadParams},
    error::ApiError,
    extract::authenticate,
    state::AppState,
};

/// The adapter's [`Backend`]: every call goes through the [`Enforcer`].
pub struct ServerBackend {
    enforcer: Enforcer,
    schema: SchemaService,
}

impl ServerBackend {
    pub fn new(enforcer: Enforcer, schema: SchemaService) -> Self {
        ServerBackend { enforcer, schema }
    }
}

/// The error REST would answer with, as the adapter's error type: code,
/// message and details are read from [`ApiError::into_response`], so MCP and
/// REST report one failure identically by construction.
async fn tool_error(e: ApiError) -> ToolError {
    let resp = e.into_response();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let err = &body["error"];
    let mut out = ToolError::new(
        status.as_u16(),
        err["code"].as_str().unwrap_or("internal_error"),
        err["message"].as_str().unwrap_or("internal error"),
    );
    if let Some(d) = err.get("details") {
        out = out.with_details(d.clone());
    }
    out
}

#[async_trait]
impl Backend for ServerBackend {
    fn snapshot(&self) -> Arc<SchemaSnapshot> {
        self.schema.snapshot()
    }

    async fn readable_fields(
        &self,
        who: &Accountability,
        collection: &str,
    ) -> Result<Option<Vec<String>>, ToolError> {
        match self.enforcer.readable_fields(who, collection) {
            Ok(f) => Ok(f),
            Err(e) => Err(tool_error(e).await),
        }
    }

    async fn read(
        &self,
        who: &Accountability,
        collection: &str,
        p: McpReadParams,
    ) -> Result<Output, ToolError> {
        let params = ReadParams {
            fields: p.fields,
            filter: p.filter,
            sort: p.sort,
            limit: p.limit,
            offset: p.offset,
            total_count: p.total_count,
        };
        match self.enforcer.read(who, collection, params).await {
            Ok(o) => Ok(o),
            Err(e) => Err(tool_error(e).await),
        }
    }
}

/// The routes, or nothing when MCP is disabled.
pub fn routes(state: &AppState) -> Router<AppState> {
    let options = state.mcp.as_ref().clone();
    if !options.enabled {
        return Router::new();
    }
    let backend = Arc::new(ServerBackend::new(state.enforcer(), state.schema.clone()));
    let service = ochna_mcp::streamable_http_service(backend, options);
    Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(state.clone(), mcp_auth))
}

/// A 401 with a `WWW-Authenticate: Bearer` challenge, which MCP clients use
/// to tell the user that a token is needed.
fn challenge(e: ApiError) -> Response {
    let mut resp = e.into_response();
    if resp.status() == StatusCode::UNAUTHORIZED {
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Bearer realm="ochna""#),
        );
    }
    resp
}

/// Authenticate like REST and hand the caller to the MCP handler through the
/// request extensions.
async fn mcp_auth(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let (mut parts, body) = req.into_parts();
    let who = match authenticate(&parts, &st).await {
        Ok(w) => w,
        Err(e) => return challenge(e),
    };
    if who.is_anonymous() && !st.mcp.allow_anonymous {
        return challenge(ApiError::Unauthenticated);
    }
    parts.extensions.insert(who);
    next.run(Request::from_parts(parts, body)).await
}

/// MCP options for the state (default: enabled, anonymous refused).
pub fn default_options() -> Arc<McpOptions> {
    Arc::new(McpOptions::default())
}
