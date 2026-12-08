//! Administration endpoints: roles, permissions, users and API tokens. All of
//! them need a human administrator (the [`HumanAdmin`] extractor comes first in every
//! handler, so 401/403 win over any body or path problem).

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, put},
};
use chrono::{DateTime, Utc};
use ochna_auth::{
    Action, ApprovalLevel, NewRole, NewUser, PermissionInput, Role, RoleUpdate, SecretString,
    UserStatus, UserUpdate, validate_password,
};
use ochna_query::Filter;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{data, parse_uuid};
use crate::{
    error::ApiError,
    extract::{ApiJson, ApiQuery, HumanAdmin},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/roles", get(list_roles).post(create_role))
        .route(
            "/roles/{id}",
            get(get_role).patch(update_role).delete(delete_role),
        )
        .route(
            "/roles/{id}/permissions",
            put(put_permissions).get(get_permissions),
        )
        .route("/users", get(list_users).post(create_user))
        .route(
            "/users/{id}",
            get(get_user).patch(update_user).delete(delete_user),
        )
        .route("/tokens", get(list_tokens).post(create_token))
        .route("/tokens/{id}", axum::routing::delete(revoke_token))
}

/// `Option<Option<T>>` for PATCH bodies: absent = leave alone, `null` = clear.
fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(d)?))
}

fn invalid_input(message: impl Into<String>) -> ApiError {
    ApiError::http(StatusCode::UNPROCESSABLE_ENTITY, "invalid_input", message)
}

// -------------------------------------------------------------------- roles

/// The wire form of a role; the Public pseudo role has the id `"public"`.
fn role_json(r: &Role) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
    if r.is_public() {
        v["id"] = json!("public");
    }
    v
}

/// `public` is the pseudo role (`None`); anything else must be a UUID.
fn role_ref(raw: &str) -> Result<Option<Uuid>, ApiError> {
    if raw == "public" {
        return Ok(None);
    }
    parse_uuid(raw, "role").map(Some)
}

async fn list_roles(_a: HumanAdmin, State(st): State<AppState>) -> Result<Json<Value>, ApiError> {
    let roles = st.auth.list_roles().await?;
    Ok(data(roles.iter().map(role_json).collect::<Vec<_>>()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRoleBody {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    admin_access: bool,
    #[serde(default)]
    app_access: bool,
    /// The highest risk class of change set the role may approve (ADR-015).
    #[serde(default)]
    approve_change_sets: ApprovalLevel,
}

async fn create_role(
    _a: HumanAdmin,
    State(st): State<AppState>,
    ApiJson(b): ApiJson<CreateRoleBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let role = st
        .auth
        .create_role(NewRole {
            name: b.name,
            description: b.description,
            admin_access: b.admin_access,
            app_access: b.app_access,
            approve_change_sets: b.approve_change_sets,
        })
        .await?;
    Ok((StatusCode::CREATED, data(role_json(&role))))
}

async fn get_role(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let role = match role_ref(&id)? {
        None => Role::public(),
        Some(id) => st.auth.get_role(id).await?,
    };
    Ok(data(role_json(&role)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateRoleBody {
    name: Option<String>,
    description: Option<String>,
    admin_access: Option<bool>,
    app_access: Option<bool>,
    approve_change_sets: Option<ApprovalLevel>,
}

async fn update_role(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
    ApiJson(b): ApiJson<UpdateRoleBody>,
) -> Result<Json<Value>, ApiError> {
    let Some(id) = role_ref(&id)? else {
        return Err(ApiError::invalid_operation(
            "the Public role cannot be changed; set its permissions instead",
        ));
    };
    if b.name.is_none()
        && b.description.is_none()
        && b.admin_access.is_none()
        && b.app_access.is_none()
        && b.approve_change_sets.is_none()
    {
        return Err(ApiError::invalid_operation("nothing to update"));
    }
    let role = st
        .auth
        .update_role(
            id,
            RoleUpdate {
                name: b.name,
                description: b.description,
                admin_access: b.admin_access,
                app_access: b.app_access,
                approve_change_sets: b.approve_change_sets,
            },
        )
        .await?;
    Ok(data(role_json(&role)))
}

async fn delete_role(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let Some(id) = role_ref(&id)? else {
        return Err(ApiError::invalid_operation(
            "the Public role cannot be deleted",
        ));
    };
    st.auth.delete_role(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// -------------------------------------------------------------- permissions

/// One permission as sent by a client. `id` and `role_id` are accepted and
/// ignored so the result of a GET can be PUT back unchanged.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionBody {
    #[serde(default)]
    #[allow(dead_code)]
    id: Option<Value>,
    #[serde(default)]
    #[allow(dead_code)]
    role_id: Option<Value>,
    collection: String,
    action: Action,
    #[serde(default)]
    fields: Option<Vec<String>>,
    #[serde(default)]
    filter: Option<Value>,
    #[serde(default)]
    validation: Option<Value>,
    #[serde(default)]
    presets: Option<Value>,
}

impl PermissionBody {
    /// `filter` and `validation` must parse in the filter language.
    fn into_input(self) -> Result<PermissionInput, ApiError> {
        for (what, v) in [("filter", &self.filter), ("validation", &self.validation)] {
            if let Some(v) = v {
                Filter::from_json(v)
                    .map_err(|e| invalid_input(format!("permission {what}: {e}")))?;
            }
        }
        Ok(PermissionInput {
            collection: self.collection,
            action: self.action,
            fields: self.fields,
            filter: self.filter,
            validation: self.validation,
            presets: self.presets,
        })
    }
}

async fn get_permissions(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let role = role_ref(&id)?;
    if let Some(role) = role {
        st.auth.get_role(role).await?; // 404 for an unknown role
    }
    Ok(data(st.auth.list_permissions(role).await?))
}

async fn put_permissions(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Vec<PermissionBody>>,
) -> Result<Json<Value>, ApiError> {
    let role = role_ref(&id)?;
    let inputs = body
        .into_iter()
        .map(PermissionBody::into_input)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(data(st.auth.set_permissions(role, inputs).await?))
}

// -------------------------------------------------------------------- users

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListUsersQuery {
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_users(
    _a: HumanAdmin,
    State(st): State<AppState>,
    ApiQuery(q): ApiQuery<ListUsersQuery>,
) -> Result<Json<Value>, ApiError> {
    let limit = q.limit.unwrap_or(100);
    if !(1..=1000).contains(&limit) {
        return Err(ApiError::http(
            StatusCode::BAD_REQUEST,
            "limit_exceeded",
            "limit must be between 1 and 1000",
        ));
    }
    let offset = q.offset.unwrap_or(0);
    if offset < 0 {
        return Err(ApiError::BadRequest("offset must not be negative".into()));
    }
    Ok(data(st.auth.list_users(limit, offset).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateUserBody {
    email: String,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
    #[serde(default)]
    role_id: Option<Uuid>,
}

async fn create_user(
    _a: HumanAdmin,
    State(st): State<AppState>,
    ApiJson(b): ApiJson<CreateUserBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = st
        .auth
        .create_user(NewUser {
            email: b.email,
            password: b.password.map(SecretString::new),
            first_name: b.first_name,
            last_name: b.last_name,
            role_id: b.role_id,
        })
        .await?;
    Ok((StatusCode::CREATED, data(user)))
}

async fn get_user(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = parse_uuid(&id, "user")?;
    Ok(data(st.auth.get_user(id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchUserBody {
    email: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    first_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    last_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    role_id: Option<Option<Uuid>>,
    status: Option<String>,
    password: Option<String>,
}

async fn update_user(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
    ApiJson(b): ApiJson<PatchUserBody>,
) -> Result<Json<Value>, ApiError> {
    let id = parse_uuid(&id, "user")?;
    let status = match b.status.as_deref() {
        None => None,
        Some("active") => Some(UserStatus::Active),
        Some("suspended") => Some(UserStatus::Suspended),
        Some(other) => {
            return Err(invalid_input(format!(
                "status must be 'active' or 'suspended', got '{other}'"
            )));
        }
    };
    if b.email.is_none()
        && b.first_name.is_none()
        && b.last_name.is_none()
        && b.role_id.is_none()
        && status.is_none()
        && b.password.is_none()
    {
        return Err(ApiError::invalid_operation("nothing to update"));
    }
    let current = st.auth.get_user(id).await?;
    // Check the password before anything is changed, so a weak one does not
    // leave a half-applied update behind.
    if let Some(pw) = &b.password {
        let email = b.email.as_deref().unwrap_or(&current.email).to_lowercase();
        validate_password(pw, Some(email.trim()))?;
    }
    let mut user = st
        .auth
        .update_user(
            id,
            UserUpdate {
                email: b.email,
                first_name: b.first_name,
                last_name: b.last_name,
                role_id: b.role_id,
                status,
            },
        )
        .await?;
    if let Some(pw) = b.password {
        // Ends all sessions of the user.
        st.auth.set_password(id, &pw).await?;
        user = st.auth.get_user(id).await?;
    }
    Ok(data(user))
}

async fn delete_user(
    HumanAdmin(who): HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = parse_uuid(&id, "user")?;
    if id == who.user_id {
        return Err(ApiError::invalid_operation(
            "you cannot delete your own account",
        ));
    }
    st.auth.delete_user(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- tokens

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListTokensQuery {
    user_id: Option<Uuid>,
}

async fn list_tokens(
    HumanAdmin(who): HumanAdmin,
    State(st): State<AppState>,
    ApiQuery(q): ApiQuery<ListTokensQuery>,
) -> Result<Json<Value>, ApiError> {
    let user_id = match q.user_id {
        Some(u) => {
            st.auth.get_user(u).await?; // 404 for an unknown user
            u
        }
        None => who.user_id,
    };
    Ok(data(st.auth.list_api_tokens(user_id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTokenBody {
    name: String,
    #[serde(default)]
    user_id: Option<Uuid>,
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
}

async fn create_token(
    HumanAdmin(who): HumanAdmin,
    State(st): State<AppState>,
    ApiJson(b): ApiJson<CreateTokenBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user_id = b.user_id.unwrap_or(who.user_id);
    let created = st
        .auth
        .create_api_token(user_id, &b.name, b.expires_at)
        .await?;
    let mut body = serde_json::to_value(&created.info)
        .map_err(|e| ApiError::internal(format!("serialise token: {e}")))?;
    // The only time the secret is ever shown.
    body["token"] = json!(created.token.expose());
    Ok((StatusCode::CREATED, data(body)))
}

async fn revoke_token(
    _a: HumanAdmin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = parse_uuid(&id, "token")?;
    st.auth.revoke_api_token(id).await?;
    Ok(StatusCode::NO_CONTENT)
}
