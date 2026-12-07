//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_auth::AuthService;
use ochna_graphql::{GraphqlOptions, GraphqlService};
use ochna_schema::SchemaService;

use crate::openapi::OpenApiCache;

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub openapi: Arc<OpenApiCache>,
    pub graphql: Arc<GraphqlService>,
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
        }
    }

    /// Use these GraphQL options (limits, introspection, playground).
    pub fn with_graphql(mut self, options: GraphqlOptions) -> Self {
        self.graphql = crate::graphql::service(self.schema.clone(), self.auth.clone(), options);
        self
    }
}
