//! `POST /graphql`: the GraphQL adapter mounted into the server.
//!
//! This file only connects `ochna-graphql` to the server: it authenticates the
//! request exactly as REST does (the [`Auth`] extractor), implements the
//! adapter's [`Backend`] on top of the [`Enforcer`] (the single enforcement
//! point), and renders the response. No permission logic lives here or in the
//! adapter.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::post,
};
use ochna_auth::{Accountability, Action};
use ochna_graphql::{Backend, GqlError, GraphqlService, ReadParams as GqlReadParams};
use ochna_query::{Output, Record, Target, WorkflowOp};
use ochna_schema::{SchemaService, SchemaSnapshot};
use serde_json::{Value, json};

use crate::{
    enforce::{Enforcer, ReadParams},
    error::ApiError,
    extract::Auth,
    state::AppState,
};

pub use ochna_graphql::GraphqlOptions;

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

/// The error REST would answer with, as the adapter's error type: the code,
/// message and details come from [`ApiError::into_response`], so both
/// protocols report one failure identically by construction.
async fn gql_error(e: ApiError) -> GqlError {
    let resp = e.into_response();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let err = &body["error"];
    let mut out = GqlError::new(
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

    async fn read(
        &self,
        who: &Accountability,
        collection: &str,
        p: GqlReadParams,
    ) -> Result<Output, GqlError> {
        let params = ReadParams {
            fields: p.fields,
            filter: p.filter,
            sort: p.sort,
            limit: p.limit,
            offset: p.offset,
            total_count: p.total_count,
            version: p.version,
        };
        match self.enforcer.read(who, collection, params).await {
            Ok(o) => Ok(o),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn create(
        &self,
        who: &Accountability,
        collection: &str,
        items: Vec<Record>,
    ) -> Result<Vec<Record>, GqlError> {
        match self.enforcer.create(who, collection, items).await {
            Ok(r) => Ok(r),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn update(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        patch: Record,
    ) -> Result<Vec<Record>, GqlError> {
        match self.enforcer.update(who, collection, target, patch).await {
            Ok(r) => Ok(r),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn update_with(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        patch: Record,
        expected_draft_version: Option<i64>,
    ) -> Result<Vec<Record>, GqlError> {
        match self
            .enforcer
            .update_with(who, collection, target, patch, expected_draft_version)
            .await
        {
            Ok(r) => Ok(r.rows),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn draft_info(
        &self,
        who: &Accountability,
        collection: &str,
        id: uuid::Uuid,
    ) -> Result<Record, GqlError> {
        match self.enforcer.draft_info(who, collection, id).await {
            Ok(r) => Ok(r),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn discard_draft(
        &self,
        who: &Accountability,
        collection: &str,
        id: uuid::Uuid,
        expected_draft_version: Option<i64>,
    ) -> Result<Record, GqlError> {
        match self
            .enforcer
            .discard_draft(who, collection, id, expected_draft_version)
            .await
        {
            Ok(r) => Ok(r),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn delete(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
    ) -> Result<Vec<Record>, GqlError> {
        match self.enforcer.delete(who, collection, target).await {
            Ok(r) => Ok(r),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn workflow(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        op: WorkflowOp,
    ) -> Result<Vec<Record>, GqlError> {
        match self.enforcer.workflow(who, collection, target, op).await {
            Ok(r) => Ok(r),
            Err(e) => Err(gql_error(e).await),
        }
    }

    async fn authorize(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Result<(), GqlError> {
        match self.enforcer.authorize(who, collection, action) {
            Ok(()) => Ok(()),
            Err(e) => Err(gql_error(e).await),
        }
    }
}

/// The adapter for a node: its backend and options.
pub fn service(
    schema: SchemaService,
    auth: ochna_auth::AuthService,
    flex: Option<ochna_flex::FlexStore>,
    options: GraphqlOptions,
) -> Arc<GraphqlService> {
    let backend = ServerBackend::new(Enforcer::new(schema.clone(), auth).with_flex(flex), schema);
    Arc::new(GraphqlService::new(Arc::new(backend), options))
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/graphql", post(graphql).get(playground))
}

/// A GraphQL-shaped error body (`{"errors": [...]}`) with `status`.
async fn error_response(e: ApiError) -> Response {
    let g = gql_error(e).await;
    let status = StatusCode::from_u16(g.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut ext = json!({ "code": g.code, "status": g.status });
    if let Some(d) = g.details {
        ext["details"] = d;
    }
    (
        status,
        Json(json!({ "errors": [{ "message": g.message, "extensions": ext }] })),
    )
        .into_response()
}

async fn graphql(
    State(st): State<AppState>,
    auth: Result<Auth, ApiError>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Authentication first, like every REST handler: a bad credential is a
    // 401 (never anonymous), whatever the body says.
    let Auth(who) = match auth {
        Ok(a) => a,
        Err(e) => return error_response(e).await,
    };
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            let v = v.trim().to_ascii_lowercase();
            v.starts_with("application/json") || v.starts_with("application/graphql-response+json")
        });
    if !is_json {
        return error_response(ApiError::BadRequest(
            "the content type must be application/json".into(),
        ))
        .await;
    }
    let request: ochna_graphql::Request = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error_response(ApiError::BadRequest(format!(
                "the body is not a GraphQL request ({{\"query\": ..., \"variables\"?: ..., \"operationName\"?: ...}}): {e}"
            )))
            .await;
        }
    };
    if request.query.trim().is_empty() {
        return error_response(ApiError::BadRequest("the request has no query".into())).await;
    }
    let response = st.graphql.execute(who, request).await;
    Json(response).into_response()
}

async fn playground(State(st): State<AppState>) -> Response {
    if !st.graphql.options().playground {
        return ApiError::not_found(
            "the GraphQL playground is disabled (set OCHNA_GRAPHQL_PLAYGROUND=true); POST queries to /graphql",
        )
        .into_response();
    }
    ([(header::CACHE_CONTROL, "no-store")], Html(PLAYGROUND_HTML)).into_response()
}

/// GraphiQL, loaded from a CDN (this page is for development; it is off by default).
const PLAYGROUND_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>Ochna GraphQL</title>
<link rel="stylesheet" href="https://unpkg.com/graphiql@3/graphiql.min.css">
</head>
<body style="margin:0;height:100vh">
<div id="graphiql" style="height:100vh">Loading GraphiQL...</div>
<script crossorigin src="https://unpkg.com/react@18/umd/react.production.min.js"></script>
<script crossorigin src="https://unpkg.com/react-dom@18/umd/react-dom.production.min.js"></script>
<script crossorigin src="https://unpkg.com/graphiql@3/graphiql.min.js"></script>
<script>
  const fetcher = GraphiQL.createFetcher({ url: window.location.pathname });
  ReactDOM.createRoot(document.getElementById('graphiql')).render(
    React.createElement(GraphiQL, { fetcher, defaultEditorToolsVisibility: true })
  );
</script>
</body>
</html>
"#;
