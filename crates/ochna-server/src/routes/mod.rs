//! The REST adapter: thin handlers that translate HTTP into calls on the
//! enforcement point ([`crate::enforce`]) and the auth / schema services.

use std::time::Duration;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::Next,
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
pub mod expand;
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
        // outermost of ours: bound every request, then make sure the schema is current
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            fresh_schema,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            request_timeout,
        ))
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

/// How long a request may wait for the version check of [`fresh_schema`].
const FRESHNESS_CHECK_BOUND: Duration = Duration::from_secs(2);

/// Before a request is served, make sure this node's schema is not older than
/// the database's: if the last comparison is older than the lease (a node that
/// was frozen, or whose listener lost a notification) compare now and reload
/// if behind ([`ochna_schema::SchemaService::ensure_fresh`]). If the database
/// cannot be asked the request goes on with the snapshot it has (and fails by
/// itself if the database is really gone).
async fn fresh_schema(State(st): State<AppState>, req: Request, next: Next) -> Response {
    if req.uri().path() != "/health" {
        match tokio::time::timeout(FRESHNESS_CHECK_BOUND, st.schema.ensure_fresh()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::debug!(error = %e, "schema version check failed; serving the current snapshot")
            }
            Err(_) => {
                tracing::debug!("schema version check timed out; serving the current snapshot")
            }
        }
    }
    next.run(req).await
}

/// Answer `504 request_timeout` when a request takes longer than the limit
/// (`OCHNA_REQUEST_TIMEOUT_SECS`). Dropping the handler rolls an open
/// transaction back; a write that was already being committed may still have
/// been applied, so the outcome of a timed-out write is unknown. The MCP
/// endpoint streams and is not bounded here.
async fn request_timeout(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let limit = st.request_timeout;
    if limit.is_zero() || req.uri().path().starts_with("/mcp") {
        return next.run(req).await;
    }
    match tokio::time::timeout(limit, next.run(req)).await {
        Ok(resp) => resp,
        Err(_) => {
            tracing::warn!(limit_secs = limit.as_secs(), "request abandoned: timeout");
            ApiError::http(
                StatusCode::GATEWAY_TIMEOUT,
                "request_timeout",
                "the request took too long and was abandoned; if it was a write its outcome is unknown",
            )
            .into_response()
        }
    }
}

/// Readiness: the database answers **and** this node's schema is at the
/// database's version (a node that is behind catches up before it answers, so
/// a 200 never comes from a stale node). The flex database is reported but
/// does not turn the node unready: its outage degrades flex collections only,
/// and taking every node out of rotation would take the typed collections
/// down with it.
async fn ready(State(st): State<AppState>) -> Response {
    let svc = &st.schema;
    let check = tokio::time::timeout(Duration::from_secs(2), svc.refresh_if_stale()).await;
    match check {
        Ok(Ok(_)) => {
            let mut body = json!({
                "status": "ready",
                "node_id": svc.node_id(),
                "version": svc.handle().version(),
            });
            if let Some(flex) = &st.flex {
                body["flex"] = json!(if flex.store().is_available() {
                    "available"
                } else {
                    "unavailable"
                });
            }
            Json(body).into_response()
        }
        other => {
            match other {
                Ok(Err(e)) => tracing::warn!(error = %e, "readiness check failed"),
                _ => tracing::warn!("readiness check timed out"),
            }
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
