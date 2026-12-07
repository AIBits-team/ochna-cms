//! Shared state of the HTTP handlers.

use std::sync::Arc;

use ochna_auth::AuthService;
use ochna_schema::SchemaService;

use crate::openapi::OpenApiCache;

#[derive(Clone)]
pub struct AppState {
    pub schema: SchemaService,
    pub auth: AuthService,
    pub openapi: Arc<OpenApiCache>,
}

impl AppState {
    pub fn new(schema: SchemaService, auth: AuthService) -> Self {
        AppState {
            schema,
            auth,
            openapi: Arc::new(OpenApiCache::default()),
        }
    }
}
