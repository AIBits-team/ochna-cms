//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_audit::AuditService;
use ochna_auth::AuthService;
use ochna_changeset::ChangeSetService;
use ochna_graphql::{GraphqlOptions, GraphqlService};
use ochna_mcp::McpOptions;
use ochna_schema::SchemaService;
use ochna_soap::SoapService;

use crate::{enforce::Enforcer, flex::FlexRuntime, openapi::OpenApiCache};

/// Default of `OCHNA_REQUEST_TIMEOUT_SECS`.
pub const DEFAULT_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub audit: AuditService,
    pub openapi: Arc<OpenApiCache>,
    pub graphql: Arc<GraphqlService>,
    pub soap: Arc<SoapService>,
    /// Change sets. The author's autonomy level comes from the caller's
    /// account (`Accountability::autonomy`, set for agents only).
    pub changesets: ChangeSetService,
    /// MCP adapter options (`/mcp`).
    pub mcp: Arc<McpOptions>,
    /// The flex database; `None` when `OCHNA_FLEX_DATABASE_URL` is not set.
    pub flex: Option<Arc<FlexRuntime>>,
    /// Longest a request may take before it is abandoned (`504`); zero: no limit.
    pub request_timeout: std::time::Duration,
    /// Omnichannel publishing; `None` when `OCHNA_OMNI_SECRET_KEY` is not set.
    pub omni: Option<ochna_omni::Omni>,
    /// This node runs the delivery worker.
    pub omni_worker: bool,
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
            audit: AuditService::new(schema.pool().clone()),
            schema,
            auth,
            openapi: Arc::new(OpenApiCache::default()),
            graphql,
            soap: Arc::new(SoapService::default()),
            mcp: crate::mcp::default_options(),
            flex: None,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            omni: None,
            omni_worker: false,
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

    /// Serve `/omni` from this engine.
    pub fn with_omni(mut self, omni: Option<ochna_omni::Omni>, worker: bool) -> Self {
        self.omni = omni;
        self.omni_worker = worker;
        self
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

    /// Abandon requests that take longer than this (zero: no limit).
    pub fn with_request_timeout(mut self, limit: std::time::Duration) -> Self {
        self.request_timeout = limit;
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
