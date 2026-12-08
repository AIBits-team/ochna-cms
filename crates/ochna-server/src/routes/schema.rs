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
    ApplyOptions, Change, ChangeReport, CollectionDef, CollectionMode, CollectionPatch, FieldDef,
    FieldPatch, FieldType, FlexSettings, SchemaService, SchemaSnapshot, WorkflowMode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    audit::SchemaAudit,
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

impl AppState {
    /// The hook that records an applied schema change in the activity log.
    fn schema_audit<'a>(&'a self, who: &'a ochna_auth::Accountability) -> SchemaAudit<'a> {
        SchemaAudit {
            change_set: None,
            audit: &self.audit,
            who,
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
    /// `typed` (default) or `flex` (schema-flexible, needs the flex database).
    #[serde(default)]
    mode: CollectionMode,
    /// Flex only: define unknown fields from written values (default `false`:
    /// unknown fields are `422 unknown_field`, as in a typed collection).
    infer_attributes: Option<bool>,
    /// Flex only: most attributes the collection may have (default 256).
    max_attributes: Option<u32>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    agent_hint: Option<String>,
    /// `none` (default) or `draft_publish`: items get a `status` and the
    /// publish / unpublish / schedule operations (ADR-013). The managed
    /// workflow fields are added to `fields`.
    #[serde(default)]
    workflow: WorkflowMode,
    #[serde(default)]
    fields: Vec<FieldDef>,
    #[serde(default)]
    confirm: bool,
}

/// The error for a flex request on a server without a flex database.
fn flex_not_configured() -> ApiError {
    ApiError::http(
        StatusCode::UNPROCESSABLE_ENTITY,
        "flex_not_configured",
        "flex collections are not available: this server has no flex database (set OCHNA_FLEX_DATABASE_URL)",
    )
}

async fn create_collection(
    Admin(who): Admin,
    State(st): State<AppState>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
    ApiJson(body): ApiJson<CreateCollectionBody>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm || body.confirm,
    };
    let mut def = match body.mode {
        CollectionMode::Typed => {
            if body.infer_attributes.is_some() || body.max_attributes.is_some() {
                return Err(Error::validation(
                    "infer_attributes and max_attributes only exist on flex collections (mode: \"flex\")",
                )
                .into());
            }
            CollectionDef::new(body.name, body.fields)
        }
        CollectionMode::Flex => {
            if !st.schema.flex_enabled() {
                return Err(flex_not_configured());
            }
            let defaults = FlexSettings::default();
            CollectionDef::new_flex(
                body.name,
                body.fields,
                FlexSettings {
                    infer_attributes: body.infer_attributes.unwrap_or(defaults.infer_attributes),
                    max_attributes: body.max_attributes.unwrap_or(defaults.max_attributes),
                },
            )
        }
    };
    def.description = body.description;
    def.agent_hint = body.agent_hint;
    def.workflow = body.workflow;
    let report = st
        .schema
        .apply_with(Change::CreateCollection(def), opts, &st.schema_audit(&who))
        .await?;
    Ok(respond(&st.schema, report, StatusCode::CREATED))
}

async fn drop_collection(
    Admin(who): Admin,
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
        .apply_with(
            Change::DropCollection { collection: name },
            opts,
            &st.schema_audit(&who),
        )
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

/// `PATCH /schema/collections/{name}`: collection metadata (annotations, any
/// collection) and the settings of a flex collection, which need no DDL
/// (`instant`), and the promotion of a flex collection to typed (`mode`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchCollectionBody {
    infer_attributes: Option<bool>,
    max_attributes: Option<u32>,
    #[serde(default, deserialize_with = "double_option_text")]
    description: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option_text")]
    agent_hint: Option<Option<String>>,
    /// Turn the draft / publish workflow on (`draft_publish`; the items that
    /// exist become `published`) or off (`none`; drops the managed fields, a
    /// `destructive` change that needs `confirm`).
    workflow: Option<WorkflowMode>,
    /// `typed` promotes a flex collection to a typed one (ADR-018): a
    /// `rewrite` change that needs `confirm`. Nothing else can be changed in
    /// the same request, and a collection cannot go the other way.
    mode: Option<CollectionMode>,
    #[serde(default)]
    confirm: bool,
}

async fn update_collection(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(name): Path<String>,
    ApiQuery(q): ApiQuery<FlagsQuery>,
    ApiJson(body): ApiJson<PatchCollectionBody>,
) -> Result<Response, ApiError> {
    let opts = ApplyOptions {
        dry_run: q.dry_run,
        confirm: q.confirm || body.confirm,
    };
    if body.infer_attributes.is_none()
        && body.max_attributes.is_none()
        && body.description.is_none()
        && body.agent_hint.is_none()
        && body.workflow.is_none()
        && body.mode.is_none()
    {
        return Err(Error::validation(
            "nothing to change: give description, agent_hint, workflow, mode, infer_attributes and/or max_attributes",
        )
        .into());
    }
    let patch = CollectionPatch {
        description: body.description,
        agent_hint: body.agent_hint,
        infer_attributes: body.infer_attributes,
        max_attributes: body.max_attributes,
        workflow: body.workflow,
        mode: body.mode,
    };
    let report = st
        .schema
        .apply_with(
            Change::UpdateCollection {
                collection: name,
                patch,
            },
            opts,
            &st.schema_audit(&who),
        )
        .await?;
    Ok(respond(&st.schema, report, StatusCode::OK))
}

/// `POST .../fields` takes a field definition plus an optional `confirm`.
async fn add_field(
    Admin(who): Admin,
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
        .apply_with(
            Change::AddField {
                collection: name,
                field,
            },
            opts,
            &st.schema_audit(&who),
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
    Admin(who): Admin,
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
        .apply_with(
            Change::UpdateField {
                collection: name,
                field,
                patch,
            },
            opts,
            &st.schema_audit(&who),
        )
        .await?;
    Ok(respond(&st.schema, report, StatusCode::OK))
}

async fn drop_field(
    Admin(who): Admin,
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
        .apply_with(
            Change::DropField {
                collection: name,
                field,
            },
            opts,
            &st.schema_audit(&who),
        )
        .await?;
    Ok(respond(&st.schema, report, StatusCode::OK))
}
