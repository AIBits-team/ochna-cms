//! HTTP API (Phase 0). The wire contract is documented in `docs/api-phase0.md`.

use axum::{
    Json, Router,
    extract::{
        FromRequest, FromRequestParts, Path, Query, Request, State, rejection::JsonRejection,
    },
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use ochna_core::{Error, Value};
use ochna_schema::{
    ApplyOptions, Change, ChangeReport, CollectionDef, FieldDef, FieldPatch, FieldType,
    SchemaService, SchemaSnapshot,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use tower_http::{cors::CorsLayer, trace::TraceLayer};

use crate::error::ApiError;

pub fn router(service: SchemaService) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/schema", get(get_schema))
        .route("/schema/collections", post(create_collection))
        .route(
            "/schema/collections/{name}",
            axum::routing::delete(drop_collection),
        )
        .route("/schema/collections/{name}/fields", post(add_field))
        .route(
            "/schema/collections/{name}/fields/{field}",
            patch(update_field).delete(drop_field),
        )
        .layer(TraceLayer::new_for_http())
        // Dev-permissive CORS: the admin UI is served from another origin.
        .layer(CorsLayer::permissive())
        .with_state(service)
}

// ---------- extractors ----------

/// JSON body extractor that reports malformed input in our error shape.
struct ApiJson<T>(T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(ApiJson(v)),
            Err(rej) => Err(match rej {
                // Well-formed JSON of the wrong shape (unknown field, bad type name, ...)
                JsonRejection::JsonDataError(e) => {
                    ApiError::Domain(Error::Validation(e.body_text()))
                }
                other => ApiError::BadRequest(other.body_text()),
            }),
        }
    }
}

/// Query string flags shared by all mutating endpoints.
#[derive(Debug, Default, Deserialize)]
struct FlagsQuery {
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    confirm: bool,
}

struct ApiQuery<T>(T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(v)| ApiQuery(v))
            .map_err(|e| ApiError::BadRequest(e.body_text()))
    }
}

// ---------- responses ----------

#[derive(Serialize)]
struct SchemaResponse<'a> {
    node_id: &'a str,
    #[serde(flatten)]
    snapshot: &'a SchemaSnapshot,
}

#[derive(Serialize)]
struct ChangeResponse<'a> {
    node_id: &'a str,
    #[serde(flatten)]
    report: &'a ChangeReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<serde_json::Value>,
}

/// Turn a report into a response: 409 if confirmation is required, otherwise
/// `ok_status` (201 for creations, 200 otherwise).
fn respond(service: &SchemaService, report: ChangeReport, ok_status: StatusCode) -> Response {
    if report.confirmation_required {
        let error = json!({
            "code": "confirmation_required",
            "message": format!(
                "this change is classified '{}' and was NOT applied; repeat the request with \"confirm\": true to execute it",
                report.class.as_str()
            ),
        });
        let body = ChangeResponse {
            node_id: service.node_id(),
            report: &report,
            error: Some(error),
        };
        return (StatusCode::CONFLICT, Json(body)).into_response();
    }
    // 201 only if something was really created; dry-runs and no-ops are 200.
    let status = if report.applied {
        ok_status
    } else {
        StatusCode::OK
    };
    let body = ChangeResponse {
        node_id: service.node_id(),
        report: &report,
        error: None,
    };
    (status, Json(body)).into_response()
}

// ---------- handlers ----------

async fn health() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

async fn ready(State(svc): State<SchemaService>) -> Response {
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

async fn get_schema(State(svc): State<SchemaService>) -> Response {
    let snapshot = svc.snapshot();
    let body = SchemaResponse {
        node_id: svc.node_id(),
        snapshot: &snapshot,
    };
    Json(body).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateCollectionBody {
    name: String,
    #[serde(default)]
    fields: Vec<FieldDef>,
    #[serde(default)]
    confirm: bool,
}

async fn create_collection(
    State(svc): State<SchemaService>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
    ApiJson(body): ApiJson<CreateCollectionBody>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm || body.confirm,
    };
    let def = CollectionDef::new(body.name, body.fields);
    let report = svc.apply(Change::CreateCollection(def), opts).await?;
    Ok(respond(&svc, report, StatusCode::CREATED))
}

async fn drop_collection(
    State(svc): State<SchemaService>,
    Path(name): Path<String>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm,
    };
    let report = svc
        .apply(Change::DropCollection { collection: name }, opts)
        .await?;
    Ok(respond(&svc, report, StatusCode::OK))
}

/// `POST .../fields` takes a field definition plus an optional `confirm`.
async fn add_field(
    State(svc): State<SchemaService>,
    Path(name): Path<String>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
    ApiJson(mut body): ApiJson<serde_json::Map<String, serde_json::Value>>,
) -> Result<Response, ApiError> {
    let confirm_in_body = match body.remove("confirm") {
        None => false,
        Some(serde_json::Value::Bool(b)) => b,
        Some(_) => return Err(Error::validation("'confirm' must be a boolean").into()),
    };
    let field: FieldDef = serde_json::from_value(serde_json::Value::Object(body))
        .map_err(|e| Error::validation(e.to_string()))?;
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm || confirm_in_body,
    };
    let report = svc
        .apply(
            Change::AddField {
                collection: name,
                field,
            },
            opts,
        )
        .await?;
    Ok(respond(&svc, report, StatusCode::CREATED))
}

/// Distinguishes an absent key from an explicit `null` (clear the default).
fn double_option<'de, D>(d: D) -> Result<Option<Option<Value>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<Value>::deserialize(d)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchFieldBody {
    /// New name (rename).
    name: Option<String>,
    #[serde(rename = "type")]
    field_type: Option<FieldType>,
    nullable: Option<bool>,
    unique: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    default: Option<Option<Value>>,
    #[serde(default)]
    confirm: bool,
}

async fn update_field(
    State(svc): State<SchemaService>,
    Path((name, field)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
    ApiJson(body): ApiJson<PatchFieldBody>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm || body.confirm,
    };
    let patch = FieldPatch {
        name: body.name,
        field_type: body.field_type,
        nullable: body.nullable,
        unique: body.unique,
        default: body.default,
    };
    let report = svc
        .apply(
            Change::UpdateField {
                collection: name,
                field,
                patch,
            },
            opts,
        )
        .await?;
    Ok(respond(&svc, report, StatusCode::OK))
}

async fn drop_field(
    State(svc): State<SchemaService>,
    Path((name, field)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm,
    };
    let report = svc
        .apply(
            Change::DropField {
                collection: name,
                field,
            },
            opts,
        )
        .await?;
    Ok(respond(&svc, report, StatusCode::OK))
}
