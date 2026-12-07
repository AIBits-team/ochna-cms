//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_audit::AuditService;
use ochna_auth::{Accountability, AuthService};
use ochna_changeset::{ChangeSetService, Level};
use ochna_graphql::{GraphqlOptions, GraphqlService};
use ochna_mcp::McpOptions;
use ochna_schema::SchemaService;
use ochna_soap::SoapService;

use crate::{enforce::Enforcer, flex::FlexRuntime, openapi::OpenApiCache};

/// Finds the autonomy level of a caller proposing a change set. Until agent
/// accounts (which carry an autonomy level) are merged, nobody has one, so
/// every change set waits for a person; tests and embedders can set one.
pub type AutonomyResolver = Arc<dyn Fn(&Accountability) -> Option<Level> + Send + Sync>;

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub audit: AuditService,
    pub openapi: Arc<OpenApiCache>,
    pub graphql: Arc<GraphqlService>,
    pub soap: Arc<SoapService>,
    pub changesets: ChangeSetService,
    pub autonomy: AutonomyResolver,
    /// MCP adapter options (`/mcp`).
    pub mcp: Arc<McpOptions>,
    /// The flex database; `None` when `OCHNA_FLEX_DATABASE_URL` is not set.
    pub flex: Option<Arc<FlexRuntime>>,
}

impl AppState {
    pub fn new(schema: SchemaService, auth: AuthService) -> Self {
        let graphql = crate::graphql::service(
            schema.clone(),
            auth.clone(),
            None,
            GraphqlOptions::default(),
        );
        let changesets = ChangeSetService::new(
            schema.clone(),
            auth.clone(),
            Arc::new(Enforcer::new(schema.clone(), auth.clone())),
        );
        AppState {
            changesets,
            autonomy: Arc::new(|_| None),
            audit: AuditService::new(schema.pool().clone()),
            schema,
            auth,
            openapi: Arc::new(OpenApiCache::default()),
            graphql,
            soap: Arc::new(SoapService::default()),
            mcp: crate::mcp::default_options(),
            flex: None,
        }
    }

    /// Serve flex collections from this flex database (REST, GraphQL and SOAP).
    pub fn with_flex(mut self, flex: Option<Arc<FlexRuntime>>) -> Self {
        self.flex = flex;
        // Change sets refuse flex collections; with the store known they say
        // so (`not_supported`) instead of `flex_unavailable`.
        self.changesets = ChangeSetService::new(
            self.schema.clone(),
            self.auth.clone(),
            Arc::new(
                Enforcer::new(self.schema.clone(), self.auth.clone())
                    .with_flex(self.flex.as_ref().map(|f| f.store().clone())),
            ),
        );
        // The GraphQL backend has its own enforcer: rebuild it around the store.
        let options = self.graphql.options().clone();
        self.with_graphql(options)
    }

    /// Use these GraphQL options (limits, introspection, playground).
    pub fn with_graphql(mut self, options: GraphqlOptions) -> Self {
        self.graphql = crate::graphql::service(
            self.schema.clone(),
            self.auth.clone(),
            self.flex.as_ref().map(|f| f.store().clone()),
            options,
        );
        self
    }

    /// Use this autonomy resolver for change set authors.
    pub fn with_autonomy(mut self, resolver: AutonomyResolver) -> Self {
        self.autonomy = resolver;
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
