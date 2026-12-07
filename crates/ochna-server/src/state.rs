//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_auth::AuthService;
use ochna_graphql::{GraphqlOptions, GraphqlService};
use ochna_mcp::McpOptions;
use ochna_schema::SchemaService;
use ochna_soap::SoapService;

use crate::openapi::OpenApiCache;

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub openapi: Arc<OpenApiCache>,
    pub graphql: Arc<GraphqlService>,
    pub soap: Arc<SoapService>,
    /// MCP adapter options (`/mcp`).
    pub mcp: Arc<McpOptions>,
}

impl AppState {
    pub fn new(schema: SchemaService, auth: AuthService) -> Self {
        let graphql =
            crate::graphql::service(schema.clone(), auth.clone(), GraphqlOptions::default());
        AppState {
            schema,
            auth,
            openapi: Arc::new(OpenApiCache::default()),
            graphql,
            soap: Arc::new(SoapService::default()),
            mcp: crate::mcp::default_options(),
        }
    }

    /// Use these GraphQL options (limits, introspection, playground).
    pub fn with_graphql(mut self, options: GraphqlOptions) -> Self {
        self.graphql = crate::graphql::service(self.schema.clone(), self.auth.clone(), options);
        self
    }

    /// Use these MCP options (enabled, anonymous access, limits).
    pub fn with_mcp(mut self, options: McpOptions) -> Self {
        self.mcp = Arc::new(options);
        self
    }

    /// Replace the SOAP adapter's configuration.
    pub fn with_soap(mut self, config: ochna_soap::SoapConfig) -> Self {
        self.soap = Arc::new(SoapService::new(config));
        self
    }
}
