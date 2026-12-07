//! `/change-sets`: propose, inspect, approve, reject and undo change sets
//! (`ochna-changeset`, ADR-012, `docs/change-sets.md`).
//!
//! * Proposing needs an authenticated caller. The plan runs with the
//!   caller's permissions and reports denials per operation (the set is then
//!   stored as `rejected`) instead of failing the request.
//! * A set proposed by a person is only applied by an explicit approve. A
//!   set from automation (an API token today, agent accounts later) whose
//!   decision is `auto_apply` is applied right away. Nobody has an autonomy
//!   level until agent accounts are merged, so in practice everything waits
//!   for approval.
//! * Approving needs an administrator (the minimal rule). The set is applied
//!   with the AUTHOR's permissions, not the approver's.
//! * Administrators see every set; other callers see their own. Inverses
//!   (which hold the before-state of rows) are shown to administrators only.

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use ochna_auth::{API_TOKEN_PREFIX, Accountability};
use ochna_changeset::{Author, AuthorKind, ChangeOp, ChangeSet, ListFilter, Proposal, Status};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{data, parse_uuid};
use crate::{
    error::ApiError,
    extract::{Admin, ApiJson, ApiQuery, Authed},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/change-sets", get(list).post(propose))
        .route("/change-sets/{id}", get(get_one))
        .route("/change-sets/{id}/plan", post(replan))
        .route("/change-sets/{id}/approve", post(approve))
        .route("/change-sets/{id}/reject", post(reject))
        .route("/change-sets/{id}/undo", post(undo))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeBody {
    #[serde(default)]
    title: String,
    #[serde(default)]
    reason: String,
    ops: Vec<ChangeOp>,
    /// The person an agent acts for (informational).
    #[serde(default)]
    on_behalf_of: Option<Uuid>,
}

/// How the caller authenticated: a static API token counts as automation.
fn author_of(st: &AppState, who: &Accountability, headers: &HeaderMap) -> Author {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(ochna_auth::bearer_from_header)
        .unwrap_or("");
    let kind = if token.trim().starts_with(API_TOKEN_PREFIX) {
        AuthorKind::ApiToken
    } else {
        AuthorKind::User
    };
    Author {
        kind,
        id: who.user_id,
        on_behalf_of: None,
        autonomy: (st.autonomy)(who),
    }
}

fn is_admin(who: &Accountability) -> bool {
    who.admin && !who.is_anonymous()
}

/// The JSON view of a set for `who`: inverses and restored rows only for
/// administrators.
fn view(set: &ChangeSet, who: &Accountability) -> Result<Value, ApiError> {
    let mut v = serde_json::to_value(set).map_err(|e| ApiError::internal(e.to_string()))?;
    if !is_admin(who)
        && let Some(ops) = v["ops"].as_array_mut()
    {
        for op in ops {
            if !op["inverse"].is_null() {
                op["inverse"] = Value::Null;
                op["inverse_redacted"] = json!(true);
            }
            if op["payload"]["kind"] == "item_restore" {
                let id = op["payload"]["data"]["id"].clone();
                op["payload"]["data"] = json!({ "id": id });
                op["payload_redacted"] = json!(true);
            }
        }
    }
    Ok(v)
}

fn visible(set: &ChangeSet, who: &Accountability) -> Result<(), ApiError> {
    if is_admin(who) || set.author.id == who.user_id {
        Ok(())
    } else {
        // Do not reveal that the set exists.
        Err(ApiError::not_found("change set not found"))
    }
}

async fn propose(
    Authed(who): Authed,
    State(st): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ProposeBody>,
) -> Result<Response, ApiError> {
    let mut author = author_of(&st, &who, &headers);
    author.on_behalf_of = body.on_behalf_of;
    let proposed = st
        .changesets
        .propose(
            Proposal {
                title: body.title,
                reason: body.reason,
                ops: body.ops,
            },
            author,
        )
        .await?;
    let body = json!({
        "change_set": view(&proposed.change_set, &who)?,
        "plan": proposed.plan,
        "decision": proposed.decision,
        "applied": proposed.applied,
    });
    Ok((StatusCode::CREATED, data(body)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    status: Option<String>,
    limit: Option<u32>,
    offset: Option<u64>,
}

async fn list(
    Authed(who): Authed,
    State(st): State<AppState>,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    let status = q
        .status
        .as_deref()
        .map(|s| s.parse::<Status>())
        .transpose()
        .map_err(|e| ApiError::invalid_value("status", e))?;
    let sets = st
        .changesets
        .list(ListFilter {
            status,
            author_id: (!is_admin(&who)).then_some(who.user_id),
            limit: q.limit,
            offset: q.offset.unwrap_or(0),
        })
        .await?;
    let views = sets
        .iter()
        .map(|s| view(s, &who))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(data(views).into_response())
}

async fn get_one(
    Authed(who): Authed,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    let set = st.changesets.get(id).await?;
    visible(&set, &who)?;
    Ok(data(view(&set, &who)?).into_response())
}

async fn replan(
    Authed(who): Authed,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    visible(&st.changesets.get(id).await?, &who)?;
    let (plan, decision) = st.changesets.plan(id).await?;
    Ok(data(json!({ "plan": plan, "decision": decision })).into_response())
}

async fn approve(
    Admin(who): Admin,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    let set = st.changesets.approve(id, &who).await?;
    Ok(data(view(&set, &who)?).into_response())
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RejectBody {
    #[serde(default)]
    note: Option<String>,
}

async fn reject(
    Authed(who): Authed,
    State(st): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    let body: RejectBody = if body.iter().all(u8::is_ascii_whitespace) {
        RejectBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::Domain(ochna_core::Error::validation(e.to_string())))?
    };
    visible(&st.changesets.get(id).await?, &who)?;
    let set = st.changesets.reject(id, &who, body.note).await?;
    Ok(data(view(&set, &who)?).into_response())
}

async fn undo(
    Authed(who): Authed,
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    visible(&st.changesets.get(id).await?, &who)?;
    let author = author_of(&st, &who, &headers);
    let proposed = st.changesets.undo(id, &who, author).await?;
    let body = json!({
        "change_set": view(&proposed.change_set, &who)?,
        "plan": proposed.plan,
        "decision": proposed.decision,
        "applied": proposed.applied,
    });
    Ok((StatusCode::CREATED, data(body)).into_response())
}
