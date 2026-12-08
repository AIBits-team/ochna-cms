//! `/auth/login`, `/auth/refresh`, `/auth/logout` and `/users/me`.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use ochna_auth::AuthError;
use serde::Deserialize;
use serde_json::{Value, json};

use super::data;
use crate::{
    error::ApiError,
    extract::{ApiJson, Authed, ClientInfo},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/login", post(login))
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/users/me", get(me))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginBody {
    email: String,
    password: String,
}

async fn login(
    State(st): State<AppState>,
    client: ClientInfo,
    ApiJson(body): ApiJson<LoginBody>,
) -> Result<Json<Value>, ApiError> {
    let pair = st
        .auth
        .login(
            &body.email,
            &body.password,
            client.ip.as_deref(),
            client.user_agent.as_deref(),
        )
        .await?;
    Ok(data(pair))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshBody {
    refresh_token: String,
}

async fn refresh(
    State(st): State<AppState>,
    client: ClientInfo,
    ApiJson(body): ApiJson<RefreshBody>,
) -> Result<Json<Value>, ApiError> {
    let pair = st
        .auth
        .refresh(
            &body.refresh_token,
            client.ip.as_deref(),
            client.user_agent.as_deref(),
        )
        .await?;
    Ok(data(pair))
}

async fn logout(
    State(st): State<AppState>,
    ApiJson(body): ApiJson<RefreshBody>,
) -> Result<StatusCode, ApiError> {
    st.auth.logout(&body.refresh_token).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn me(Authed(who): Authed, State(st): State<AppState>) -> Result<Json<Value>, ApiError> {
    // A valid access token of a user that no longer exists is just an invalid token.
    let user = st.auth.get_user(who.user_id).await.map_err(|e| match e {
        AuthError::NotFound(_) => AuthError::TokenInvalid,
        other => other,
    })?;
    let (role, admin, app_access) = match user.role_id {
        Some(role_id) => {
            let role = st.auth.get_role(role_id).await?;
            (
                json!({ "id": role.id, "name": role.name }),
                role.admin_access,
                role.app_access,
            )
        }
        None => (Value::Null, false, false),
    };
    // What the caller may approve (ADR-015): administrators everything,
    // otherwise their role's ability; agents never approve.
    let approve_change_sets = st.auth.approval_level(&who).await?;
    let mut body = json!({
        "id": user.id,
        "email": user.email,
        "first_name": user.first_name,
        "last_name": user.last_name,
        "role": role,
        "admin": admin,
        "app_access": app_access,
        "approve_change_sets": approve_change_sets,
    });
    // An agent sees its owner as the user, plus who it is and its effective flags.
    if let Some(agent_id) = who.agent_id {
        body["admin"] = json!(who.admin);
        body["app_access"] = json!(who.app_access);
        body["agent"] = json!({
            "id": agent_id,
            "on_behalf_of": who.on_behalf_of,
            "autonomy_level": who.autonomy,
            "cap_role_id": who.agent_cap.as_ref().and_then(|c| c.cap_role_id),
        });
    }
    Ok(data(body))
}
