//! Phase 0 schema endpoints (shapes in `docs/api-phase0.md`), now behind
//! authentication: reading needs app access, changing needs an administrator.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use ochna_core::{Error, Value};
use ochna_schema::{
    ApplyOptions, Change, ChangeReport, CollectionDef, CollectionPatch, FieldDef, FieldPatch,
    FieldType, SchemaService, SchemaSnapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    error::ApiError,
    extract::{Admin, ApiJson, ApiQuery, AppAccess},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/schema", get(get_schema))
        .route("/schema/collections", post(create_collection))
        .route(
            "/schema/collections/{name}",
            patch(update_collection).delete(drop_collection),
        )
        .route("/schema/collections/{name}/fields", post(add_field))
        .route(
            "/schema/collections/{name}/fields/{field}",
            patch(update_field).delete(drop_field),
        )
}

/// Query string flags shared by all mutating endpoints.
#[derive(Debug, Default, Deserialize)]
struct FlagsQuery {
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    confirm: bool,
}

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

async fn get_schema(_who: AppAccess, State(st): State<AppState>) -> Response {
    let snapshot = st.schema.snapshot();
    let body = SchemaResponse {
        node_id: st.schema.node_id(),
        snapshot: &snapshot,
    };
    Json(body).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateCollectionBody {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    agent_hint: Option<String>,
    #[serde(default)]
    fields: Vec<FieldDef>,
    #[serde(default)]
    confirm: bool,
}

async fn create_collection(
    _who: Admin,
    State(st): State<AppState>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
    ApiJson(body): ApiJson<CreateCollectionBody>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm || body.confirm,
    };
    let mut def = CollectionDef::new(body.name, body.fields);
    def.description = body.description;
    def.agent_hint = body.agent_hint;
    let report = st.schema.apply(Change::CreateCollection(def), opts).await?;
    Ok(respond(&st.schema, report, StatusCode::CREATED))
}

async fn drop_collection(
    _who: Admin,
    State(st): State<AppState>,
    Path(name): Path<String>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm,
    };
    let report = st
        .schema
        .apply(Change::DropCollection { collection: name }, opts)
        .await?;
    Ok(respond(&st.schema, report, StatusCode::OK))
}

/// Distinguishes an absent key from an explicit `null` (clear the text).
fn double_option_text<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(d)?))
}

/// `PATCH /schema/collections/{name}`: collection metadata (annotations).
/// Metadata never needs DDL, so this is always an `instant` change.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchCollectionBody {
    #[serde(default, deserialize_with = "double_option_text")]
    description: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option_text")]
    agent_hint: Option<Option<String>>,
    #[serde(default)]
    confirm: bool,
}

async fn update_collection(
    _who: Admin,
    State(st): State<AppState>,
    Path(name): Path<String>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
    ApiJson(body): ApiJson<PatchCollectionBody>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm || body.confirm,
    };
    let patch = CollectionPatch {
        description: body.description,
        agent_hint: body.agent_hint,
    };
    let report = st
        .schema
        .apply(
            Change::UpdateCollection {
                collection: name,
                patch,
            },
            opts,
        )
        .await?;
    Ok(respond(&st.schema, report, StatusCode::OK))
}

/// `POST .../fields` takes a field definition plus an optional `confirm`.
async fn add_field(
    _who: Admin,
    State(st): State<AppState>,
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
    let report = st
        .schema
        .apply(
            Change::AddField {
                collection: name,
                field,
            },
            opts,
        )
        .await?;
    Ok(respond(&st.schema, report, StatusCode::CREATED))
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
    #[serde(default, deserialize_with = "double_option_text")]
    description: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option_text")]
    agent_hint: Option<Option<String>>,
    #[serde(default)]
    confirm: bool,
}

async fn update_field(
    _who: Admin,
    State(st): State<AppState>,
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
        description: body.description,
        agent_hint: body.agent_hint,
    };
    let report = st
        .schema
        .apply(
            Change::UpdateField {
                collection: name,
                field,
                patch,
            },
            opts,
        )
        .await?;
    Ok(respond(&st.schema, report, StatusCode::OK))
}

async fn drop_field(
    _who: Admin,
    State(st): State<AppState>,
    Path((name, field)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm,
    };
    let report = st
        .schema
        .apply(
            Change::DropField {
                collection: name,
                field,
            },
            opts,
        )
        .await?;
    Ok(respond(&st.schema, report, StatusCode::OK))
}
