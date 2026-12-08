//! `/change-sets`: propose, inspect, approve, reject and undo change sets
//! (`ochna-changeset`, ADR-012, `docs/change-sets.md`).
//!
//! * Proposing needs an authenticated caller. The plan runs with the
//!   caller's permissions and reports denials per operation (the set is then
//!   stored as `rejected`) instead of failing the request.
//! * A set proposed by a person is only applied by an explicit approve. A
//!   set from an agent (`ochna_agt_` token) is decided by the agent's
//!   autonomy level and applied right away when the decision is
//!   `auto_apply`. API tokens have no level, so their sets wait too.
//! * Approving needs a human administrator or a designated approver: a role
//!   with `approve_change_sets` covering the set's risk class, never for
//!   their own (or their agents') proposals (ADR-015). Agents never approve.
//!   The set is applied with the AUTHOR's permissions, not the approver's;
//!   only schema operations proposed by a non-administrator agent run with
//!   the approval's authority (ADR-012 amendment).
//! * Administrators and designated approvers see every set; other callers
//!   see their own (a user also sees the sets their agents proposed).
//!   Inverses (which hold the before-state of rows) are shown to
//!   administrators only.
//! * An agent's proposals count against its daily budget `max_runs_per_day`
//!   (ADR-015).

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use ochna_audit::ActivityFilter;
use ochna_auth::{API_TOKEN_PREFIX, Accountability, ApprovalLevel, Budget};
use ochna_changeset::{
    Author, AuthorKind, ChangeOp, ChangeSet, ListFilter, Proposal, Status, abilities,
};
use ochna_schema::OpClass;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{data, parse_uuid};
use crate::{
    budget,
    error::ApiError,
    extract::{ApiJson, ApiQuery, Authed},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/change-sets", get(list).post(propose))
        .route("/change-sets/{id}", get(get_one))
        .route("/change-sets/{id}/activity", get(activity))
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

/// The change set author behind a request: an agent (with its autonomy
/// level, acting for its owner), an API token (automation without a level)
/// or a person.
pub fn author_of(who: &Accountability, headers: &HeaderMap) -> Author {
    if let Some(agent) = who.agent_id {
        return Author {
            kind: AuthorKind::Agent,
            id: agent,
            on_behalf_of: Some(who.on_behalf_of.unwrap_or(who.user_id)),
            autonomy: who.autonomy,
        };
    }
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
        autonomy: None,
    }
}

fn is_admin(who: &Accountability) -> bool {
    who.is_effective_admin()
}

/// The JSON view of a set for `who`: inverses and restored rows only for
/// administrators, plus what `who` may do with it (`abilities`, from their
/// approval `level`).
fn view(
    set: &ChangeSet,
    who: &Accountability,
    level: ApprovalLevel,
    names: &Names,
) -> Result<Value, ApiError> {
    let mut v = serde_json::to_value(set).map_err(|e| ApiError::internal(e.to_string()))?;
    v["author_name"] = names.get(set.author.id).into();
    v["on_behalf_of_name"] = set.author.on_behalf_of.and_then(|o| names.get(o)).into();
    if let Some(by) = set.decided_by {
        v["decided_by_name"] = names.get(by).into();
    }
    v["abilities"] = serde_json::to_value(abilities(set, who, level))
        .map_err(|e| ApiError::internal(e.to_string()))?;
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

/// Display names of the people and agents behind change sets: an agent's name
/// or a user's email, so a reviewer sees who asked without being able to list
/// users.
#[derive(Default)]
struct Names(std::collections::HashMap<Uuid, String>);

impl Names {
    async fn load(st: &AppState, sets: &[&ChangeSet]) -> Names {
        let mut out = Names::default();
        for set in sets {
            if set.author.kind == AuthorKind::Agent
                && !out.0.contains_key(&set.author.id)
                && let Ok(a) = st.auth.get_agent(set.author.id).await
            {
                out.0.insert(a.id, a.name);
            }
            let mut users = vec![set.author.on_behalf_of, set.decided_by];
            if set.author.kind != AuthorKind::Agent {
                users.push(Some(set.author.id));
            }
            for id in users.into_iter().flatten() {
                if !out.0.contains_key(&id)
                    && let Ok(u) = st.auth.get_user(id).await
                {
                    out.0.insert(id, u.email);
                }
            }
        }
        out
    }

    fn get(&self, id: Uuid) -> Option<String> {
        self.0.get(&id).cloned()
    }
}

/// 404 unless `who` may see the set (administrators, the author, designated
/// approvers); the existence of other sets is not revealed.
async fn visible(set: &ChangeSet, who: &Accountability, st: &AppState) -> Result<(), ApiError> {
    if st.changesets.can_view(set, who).await? {
        Ok(())
    } else {
        Err(ApiError::not_found("change set not found"))
    }
}

async fn propose(
    Authed(who): Authed,
    State(st): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ProposeBody>,
) -> Result<Response, ApiError> {
    let mut author = author_of(&who, &headers);
    // One proposal, whatever happens to it (ADR-015).
    budget::consume(&st.auth, &st.audit, &who, Budget::Proposals).await?;
    // Informational for people; an agent always acts for its owner.
    if author.kind != AuthorKind::Agent {
        author.on_behalf_of = body.on_behalf_of;
    }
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
    let level = st.changesets.approval_level(&who).await?;
    let names = Names::load(&st, &[&proposed.change_set]).await;
    let body = json!({
        "change_set": view(&proposed.change_set, &who, level, &names)?,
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
    /// `instant`, `rewrite` or `destructive`.
    risk: Option<String>,
    /// The person who asked: authored it, or one of their agents did.
    author: Option<String>,
    /// One agent.
    agent: Option<String>,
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
    let risk = q
        .risk
        .as_deref()
        .map(|r| {
            serde_json::from_value::<OpClass>(Value::String(r.to_string())).map_err(|_| {
                ApiError::invalid_value("risk", "risk must be instant, rewrite or destructive")
            })
        })
        .transpose()?;
    let person = q
        .author
        .as_deref()
        .map(|a| parse_uuid(a, "author"))
        .transpose()?;
    let agent = q
        .agent
        .as_deref()
        .map(|a| parse_uuid(a, "agent"))
        .transpose()?;
    let sets = st
        .changesets
        .list_visible(
            &who,
            ListFilter {
                status,
                risk,
                person,
                agent,
                limit: q.limit,
                offset: q.offset.unwrap_or(0),
                ..Default::default()
            },
        )
        .await?;
    let level = st.changesets.approval_level(&who).await?;
    let names = Names::load(&st, &sets.iter().collect::<Vec<_>>()).await;
    let views = sets
        .iter()
        .map(|s| view(s, &who, level, &names))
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
    visible(&set, &who, &st).await?;
    let level = st.changesets.approval_level(&who).await?;
    let names = Names::load(&st, &[&set]).await;
    Ok(data(view(&set, &who, level, &names)?).into_response())
}

/// The activity trail of one set (ADR-009): its lifecycle, the schema
/// changes and the item writes it made. For anyone who may see the set;
/// people who are not administrators get the entries without the `summary`
/// of item writes (which may hold values they cannot read).
async fn activity(
    Authed(who): Authed,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    visible(&st.changesets.get(id).await?, &who, &st).await?;
    let filter = ActivityFilter {
        change_set_id: Some(id),
        ..Default::default()
    };
    let page = ochna_audit::Page {
        limit: 500,
        offset: 0,
        total_count: false,
    };
    let (rows, _) = st
        .audit
        .list_activity(&filter, page)
        .await
        .map_err(crate::audit::audit_error)?;
    let mut rows = serde_json::to_value(rows).map_err(|e| ApiError::internal(e.to_string()))?;
    if !is_admin(&who)
        && let Some(list) = rows.as_array_mut()
    {
        for r in list {
            if r["action"].as_str().is_some_and(|a| a.starts_with("item.")) {
                r["summary"] = json!({});
            }
        }
    }
    Ok(data(rows).into_response())
}

async fn replan(
    Authed(who): Authed,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    visible(&st.changesets.get(id).await?, &who, &st).await?;
    let (plan, decision) = st.changesets.plan(id).await?;
    Ok(data(json!({ "plan": plan, "decision": decision })).into_response())
}

/// Who may approve is decided by the service (ADR-015): an administrator or
/// a designated approver, never an agent.
async fn approve(
    Authed(who): Authed,
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    let set = st.changesets.approve(id, &who).await?;
    let level = st.changesets.approval_level(&who).await?;
    let names = Names::load(&st, &[&set]).await;
    Ok(data(view(&set, &who, level, &names)?).into_response())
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
    visible(&st.changesets.get(id).await?, &who, &st).await?;
    let set = st.changesets.reject(id, &who, body.note).await?;
    let level = st.changesets.approval_level(&who).await?;
    let names = Names::load(&st, &[&set]).await;
    Ok(data(view(&set, &who, level, &names)?).into_response())
}

async fn undo(
    Authed(who): Authed,
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_uuid(&id, "change set")?;
    visible(&st.changesets.get(id).await?, &who, &st).await?;
    let author = author_of(&who, &headers);
    // An undo requested by an agent is one more proposal (ADR-015).
    budget::consume(&st.auth, &st.audit, &who, Budget::Proposals).await?;
    let proposed = st.changesets.undo(id, &who, author).await?;
    let level = st.changesets.approval_level(&who).await?;
    let names = Names::load(&st, &[&proposed.change_set]).await;
    let body = json!({
        "change_set": view(&proposed.change_set, &who, level, &names)?,
        "plan": proposed.plan,
        "decision": proposed.decision,
        "applied": proposed.applied,
    });
    Ok((StatusCode::CREATED, data(body)).into_response())
}
