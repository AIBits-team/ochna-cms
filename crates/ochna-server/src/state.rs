//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_auth::{Accountability, AuthService};
use ochna_changeset::{ChangeSetService, Level};
use ochna_graphql::{GraphqlOptions, GraphqlService};
use ochna_schema::SchemaService;
use ochna_soap::SoapService;

use crate::{enforce::Enforcer, openapi::OpenApiCache};

/// Finds the autonomy level of a caller proposing a change set. Until agent
/// accounts (which carry an autonomy level) are merged, nobody has one, so
/// every change set waits for a person; tests and embedders can set one.
pub type AutonomyResolver = Arc<dyn Fn(&Accountability) -> Option<Level> + Send + Sync>;

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub openapi: Arc<OpenApiCache>,
    pub graphql: Arc<GraphqlService>,
    pub soap: Arc<SoapService>,
    pub changesets: ChangeSetService,
    pub autonomy: AutonomyResolver,
}

impl AppState {
    pub fn new(schema: SchemaService, auth: AuthService) -> Self {
        let graphql =
            crate::graphql::service(schema.clone(), auth.clone(), GraphqlOptions::default());
        let changesets = ChangeSetService::new(
            schema.clone(),
            auth.clone(),
            Arc::new(Enforcer::new(schema.clone(), auth.clone())),
        );
        AppState {
            changesets,
            autonomy: Arc::new(|_| None),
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

    /// Use this autonomy resolver for change set authors.
    pub fn with_autonomy(mut self, resolver: AutonomyResolver) -> Self {
        self.autonomy = resolver;
        self
    }

    /// Replace the SOAP adapter's configuration.
    pub fn with_soap(mut self, config: ochna_soap::SoapConfig) -> Self {
        self.soap = Arc::new(SoapService::new(config));
        self
    }
}
