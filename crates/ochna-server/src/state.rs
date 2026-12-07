//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_auth::AuthService;
use ochna_schema::SchemaService;
use ochna_soap::SoapService;

use crate::openapi::OpenApiCache;

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub openapi: Arc<OpenApiCache>,
    pub soap: Arc<SoapService>,
}

impl AppState {
    pub fn new(schema: SchemaService, auth: AuthService) -> Self {
        AppState {
            schema,
            auth,
            openapi: Arc::new(OpenApiCache::default()),
            soap: Arc::new(SoapService::default()),
        }
    }

    /// Replace the SOAP adapter's configuration.
    pub fn with_soap(mut self, config: ochna_soap::SoapConfig) -> Self {
        self.soap = Arc::new(SoapService::new(config));
        self
    }
}
