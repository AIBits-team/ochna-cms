//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_audit::AuditService;
use ochna_auth::AuthService;
use ochna_graphql::{GraphqlOptions, GraphqlService};
use ochna_schema::SchemaService;
use ochna_soap::SoapService;

use crate::openapi::OpenApiCache;

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub audit: AuditService,
    pub openapi: Arc<OpenApiCache>,
    pub graphql: Arc<GraphqlService>,
    pub soap: Arc<SoapService>,
}

impl AppState {
    pub fn new(schema: SchemaService, auth: AuthService) -> Self {
        let graphql =
            crate::graphql::service(schema.clone(), auth.clone(), GraphqlOptions::default());
        AppState {
            audit: AuditService::new(schema.pool().clone()),
            schema,
            auth,
            openapi: Arc::new(OpenApiCache::default()),
            graphql,
            soap: Arc::new(SoapService::default()),
        }
    }

    /// Use these GraphQL options (limits, introspection, playground).
    pub fn with_graphql(mut self, options: GraphqlOptions) -> Self {
        self.graphql = crate::graphql::service(self.schema.clone(), self.auth.clone(), options);
        self
    }

    /// Replace the SOAP adapter's configuration.
    pub fn with_soap(mut self, config: ochna_soap::SoapConfig) -> Self {
        self.soap = Arc::new(SoapService::new(config));
        self
    }
}
