//! Agent administration (ADR-010): agents, their tokens, pause and resume.
//!
//! Administrators only (the [`Admin`] extractor comes first in every handler),
//! and never through an agent token: an agent cannot create or change agents
//! or mint tokens, even when it is itself an admin.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::{DateTime, Utc};
use ochna_auth::{Accountability, AgentStatus, AgentUpdate, AutonomyLevel, NewAgent};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{data, parse_uuid};
use crate::{
    error::ApiError,
    extract::{Admin, ApiJson},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/agents", get(list_agents).post(create_agent))
        .route(
            "/agents/{id}",
            get(get_agent).patch(update_agent).delete(delete_agent),
        )
        .route(
            "/agents/{id}/tokens",
            get(list_agent_tokens).post(create_agent_token),
        )
        .route("/agents/{id}/tokens/{tid}", delete(revoke_agent_token))
        .route("/agents/{id}/pause", post(pause_agent))
        .route("/agents/{id}/resume", post(resume_agent))
}

/// Agents manage nothing about agents.
fn human(who: &Accountability) -> Result<(), ApiError> {
    if who.is_agent() {
        return Err(ApiError::forbidden("agents cannot manage agents"));
    }
    Ok(())
}

/// `Option<Option<T>>` for PATCH bodies: absent = leave alone, `null` = clear.
fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(d)?))
}

async fn list_agents(
    Admin(who): Admin,
    State(st): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    human(&who)?;
    Ok(data(st.auth.list_agents(None).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAgentBody {
    name: String,
    #[serde(default)]
    description: String,
    /// Defaults to the caller.
    #[serde(default)]
    owner_user_id: Option<Uuid>,
    #[serde(default)]
    autonomy_level: Option<AutonomyLevel>,
    #[serde(default)]
    cap_role_id: Option<Uuid>,
    #[serde(default)]
    max_runs_per_day: Option<i32>,
    #[serde(default)]
    max_tokens_per_day: Option<i64>,
}

async fn create_agent(
    Admin(who): Admin,
    State(st): State<AppState>,
    ApiJson(b): ApiJson<CreateAgentBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    human(&who)?;
    let agent = st
        .auth
        .create_agent(NewAgent {
            name: b.name,
            description: b.description,
            owner_user_id: b.owner_user_id.unwrap_or(who.user_id),
            autonomy_level: b.autonomy_level.unwrap_or_default(),
            cap_role_id: b.cap_role_id,
            max_runs_per_day: b.max_runs_per_day,
            max_tokens_per_day: b.max_tokens_per_day,
        })
        .await?;
    Ok((StatusCode::CREATED, data(agent)))
}

async fn get_agent(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    Ok(data(st.auth.get_agent(id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchAgentBody {
    name: Option<String>,
    description: Option<String>,
    owner_user_id: Option<Uuid>,
    status: Option<AgentStatus>,
    autonomy_level: Option<AutonomyLevel>,
    #[serde(default, deserialize_with = "nullable")]
    cap_role_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "nullable")]
    max_runs_per_day: Option<Option<i32>>,
    #[serde(default, deserialize_with = "nullable")]
    max_tokens_per_day: Option<Option<i64>>,
}

async fn update_agent(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
    ApiJson(b): ApiJson<PatchAgentBody>,
) -> Result<Json<Value>, ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    let upd = AgentUpdate {
        name: b.name,
        description: b.description,
        owner_user_id: b.owner_user_id,
        status: b.status,
        autonomy_level: b.autonomy_level,
        cap_role_id: b.cap_role_id,
        max_runs_per_day: b.max_runs_per_day,
        max_tokens_per_day: b.max_tokens_per_day,
    };
    if upd.is_empty() {
        return Err(ApiError::invalid_operation("nothing to update"));
    }
    Ok(data(st.auth.update_agent(id, upd).await?))
}

async fn delete_agent(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    st.auth.delete_agent(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pause_agent(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    Ok(data(st.auth.pause_agent(id).await?))
}

async fn resume_agent(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    Ok(data(st.auth.resume_agent(id).await?))
}

async fn list_agent_tokens(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    st.auth.get_agent(id).await?; // 404 for an unknown agent
    Ok(data(st.auth.list_agent_tokens(id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateAgentTokenBody {
    name: String,
    /// Defaults to now + `OCHNA_AGENT_TOKEN_TTL_SECS` (24 hours).
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
}

async fn create_agent_token(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
    ApiJson(b): ApiJson<CreateAgentTokenBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    let created = st
        .auth
        .create_agent_token(id, &b.name, b.expires_at)
        .await?;
    let mut body = serde_json::to_value(&created.info)
        .map_err(|e| ApiError::internal(format!("serialise token: {e}")))?;
    // The only time the secret is ever shown.
    body["token"] = json!(created.token.expose());
    Ok((StatusCode::CREATED, data(body)))
}

async fn revoke_agent_token(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path((id, tid)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    human(&who)?;
    let id = parse_uuid(&id, "agent")?;
    let tid = parse_uuid(&tid, "token")?;
    st.auth.revoke_agent_token(id, tid).await?;
    Ok(StatusCode::NO_CONTENT)
}
