//! The REST adapter: thin handlers that translate HTTP into calls on the
//! enforcement point ([`crate::enforce`]) and the auth / schema services.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use tower_http::{
    cors::{AllowOrigin, Any, CorsLayer},
    trace::TraceLayer,
};
use uuid::Uuid;

use crate::{config::CorsPolicy, enforce::Enforcer, error::ApiError, state::AppState};

pub mod activity;
pub mod admin;
pub mod agents;
pub mod auth;
pub mod change_sets;
pub mod items;
pub mod omni;
pub mod schema;
pub mod soap;

fn cors_layer(policy: &CorsPolicy) -> Option<CorsLayer> {
    let base = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::ACCEPT,
            HeaderName::from_static("mcp-protocol-version"),
            HeaderName::from_static("mcp-method"),
            HeaderName::from_static("mcp-name"),
        ])
        .expose_headers([header::RETRY_AFTER, header::WWW_AUTHENTICATE])
        .max_age(std::time::Duration::from_secs(600));
    match policy {
        CorsPolicy::None => None,
        CorsPolicy::Permissive => Some(base.allow_origin(Any)),
        CorsPolicy::Origins(list) => Some(base.allow_origin(AllowOrigin::list(
            list.iter().filter_map(|o| HeaderValue::from_str(o).ok()),
        ))),
    }
}

pub fn router(state: AppState, cors: &CorsPolicy, body_limit: usize) -> Router {
    let mut app = Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/openapi.json", get(openapi_json))
        .merge(schema::routes())
        .merge(auth::routes())
        .merge(items::routes())
        .merge(change_sets::routes())
        .merge(admin::routes())
        .merge(activity::routes())
        .merge(agents::routes())
        .merge(omni::routes())
        .merge(crate::graphql::routes())
        .merge(soap::routes())
        .merge(crate::mcp::routes(&state))
        .fallback(no_such_route)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(TraceLayer::new_for_http());
    if let Some(layer) = cors_layer(cors) {
        app = app.layer(layer);
    }
    app.with_state(state)
}

impl AppState {
    pub fn enforcer(&self) -> Enforcer {
        Enforcer::new(self.schema.clone(), self.auth.clone())
            .with_flex(self.flex.as_ref().map(|f| f.store().clone()))
    }
}

async fn health() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

async fn ready(State(st): State<AppState>) -> Response {
    let svc = &st.schema;
    match sqlx::query("SELECT 1").execute(svc.pool()).await {
        Ok(_) => Json(json!({
            "status": "ready",
            "node_id": svc.node_id(),
            "version": svc.handle().version(),
        }))
        .into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "readiness check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "status": "unavailable", "node_id": svc.node_id() })),
            )
                .into_response()
        }
    }
}

async fn openapi_json(_who: crate::extract::AppAccess, State(st): State<AppState>) -> Response {
    let body = st.openapi.get(&st.schema.snapshot());
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

async fn no_such_route() -> ApiError {
    ApiError::not_found("no such route")
}

async fn method_not_allowed() -> ApiError {
    ApiError::http(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed for this route",
    )
}

/// Path ids: anything that is not a UUID is a client error naming the field.
pub fn parse_uuid(raw: &str, what: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw)
        .map_err(|_| ApiError::invalid_value("id", format!("{what} id must be a UUID")))
}

/// Wrap a value in the success envelope.
pub fn data<T: serde::Serialize>(v: T) -> Json<serde_json::Value> {
    Json(json!({ "data": v }))
}
