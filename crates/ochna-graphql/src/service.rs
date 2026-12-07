//! The adapter's entry point: execute one GraphQL request for one caller.

use std::sync::{Arc, Mutex};

use async_graphql::{Request, Response, dataloader::DataLoader, dynamic::Schema};
use ochna_auth::Accountability;

use crate::{
    backend::{Backend, GqlError},
    error::{ensure_codes, server_error},
    limits,
    loader::RelLoader,
    options::GraphqlOptions,
    schema,
};

/// Per-request data every resolver reads: who is calling, the backend, and the
/// request's relation loader.
pub(crate) struct RequestCtx {
    pub who: Accountability,
    pub backend: Arc<dyn Backend>,
    pub loader: DataLoader<RelLoader>,
}

/// The GraphQL adapter: holds the backend, the options and the schema cache.
///
/// The schema is generated from the backend's current [`SchemaSnapshot`]
/// (`ochna_schema::SchemaSnapshot`) and cached per schema version, like the
/// OpenAPI document: the first request after a schema change rebuilds it
/// (milliseconds); every other request reuses it.
pub struct GraphqlService {
    backend: Arc<dyn Backend>,
    options: GraphqlOptions,
    cache: Mutex<Option<(i64, Arc<Schema>)>>,
}

impl GraphqlService {
    pub fn new(backend: Arc<dyn Backend>, options: GraphqlOptions) -> Self {
        GraphqlService {
            backend,
            options,
            cache: Mutex::new(None),
        }
    }

    pub fn options(&self) -> &GraphqlOptions {
        &self.options
    }

    /// The schema for the backend's current snapshot (built at most once per
    /// schema version).
    pub fn schema(&self) -> Result<Arc<Schema>, GqlError> {
        let snapshot = self.backend.snapshot();
        let mut slot = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((version, schema)) = slot.as_ref()
            && *version == snapshot.version
        {
            return Ok(schema.clone());
        }
        let version = snapshot.version;
        let schema = schema::build(snapshot, &self.options)
            .map_err(|e| GqlError::internal(format!("cannot build the GraphQL schema: {e}")))?;
        let schema = Arc::new(schema);
        *slot = Some((version, schema.clone()));
        Ok(schema)
    }

    /// The schema in GraphQL SDL (what introspection describes).
    pub fn sdl(&self) -> Result<String, GqlError> {
        Ok(self.schema()?.sdl())
    }

    /// Execute `request` as `who`. Never fails: problems are errors in the
    /// response, each with `extensions.code`.
    pub async fn execute(&self, who: Accountability, request: Request) -> Response {
        let schema = match self.schema() {
            Ok(s) => s,
            Err(e) => return Response::from_errors(vec![server_error(e)]),
        };
        // Parse once, check the limits on the document, and hand the parsed
        // document to the engine (which would otherwise walk it unchecked).
        let mut request = request;
        let variables = request.variables.clone();
        match request.parsed_query() {
            Ok(doc) => {
                if let Err(e) = limits::check(doc, &variables, &self.options, &who) {
                    return Response::from_errors(vec![server_error(e)]);
                }
            }
            Err(e) => {
                let mut errors = vec![e];
                ensure_codes(&mut errors);
                return Response::from_errors(errors);
            }
        }
        let loader = schema::new_loader(RelLoader {
            backend: self.backend.clone(),
            who: who.clone(),
            max_rows: self.options.max_relation_rows,
        });
        let request = request.data(RequestCtx {
            who,
            backend: self.backend.clone(),
            loader,
        });
        let mut response = schema.execute(request).await;
        ensure_codes(&mut response.errors);
        response
    }
}
