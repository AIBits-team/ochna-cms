//! `/mcp`: the MCP server (Streamable HTTP) mounted into the server.
//!
//! This file only connects `ochna-mcp` to the server: it authenticates the
//! request exactly as REST does (the same bearer credentials: JWT access
//! tokens and API tokens; any future kind of `Accountability` works as long
//! as `extract::authenticate` produces it), refuses callers without a
//! credential unless `OCHNA_MCP_ALLOW_ANONYMOUS` is set, and implements the
//! adapter's [`Backend`] on top of the [`Enforcer`] (the single enforcement
//! point). No permission logic lives here or in the adapter.
//!
//! `propose_changes` / `get_change_set` / `list_change_sets` go to the change
//! set service (ADR-012) exactly like `POST /change-sets`: the author is the
//! caller (an agent with its autonomy level, otherwise a person whose sets
//! always wait for approval), and nothing is applied unless the decision
//! allows it for that author.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use ochna_audit::AuditService;
use ochna_auth::{Accountability, AuthService, Budget};
use ochna_changeset::{
    ChangeOp, ChangeSet, ChangeSetService, Decision, ListFilter, PlanReport, Proposal, Status,
};
use ochna_mcp::{Backend, McpOptions, ReadParams as McpReadParams, ToolError};
use ochna_query::Output;
use ochna_schema::{SchemaService, SchemaSnapshot};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    enforce::{Enforcer, ReadParams},
    error::ApiError,
    extract::authenticate,
    state::AppState,
};

/// The adapter's [`Backend`]: every call goes through the [`Enforcer`].
pub struct ServerBackend {
    enforcer: Enforcer,
    schema: SchemaService,
    changesets: ChangeSetService,
    auth: AuthService,
    audit: AuditService,
}

impl ServerBackend {
    pub fn new(
        enforcer: Enforcer,
        schema: SchemaService,
        changesets: ChangeSetService,
        auth: AuthService,
        audit: AuditService,
    ) -> Self {
        ServerBackend {
            enforcer,
            schema,
            changesets,
            auth,
            audit,
        }
    }
}

/// The plan as shown to an agent: the report without the SQL of each step.
fn plan_preview(plan: &PlanReport) -> Value {
    let mut v = serde_json::to_value(plan).unwrap_or(Value::Null);
    if let Some(ops) = v["ops"].as_array_mut() {
        for op in ops {
            if let Some(steps) = op["steps"].as_array_mut() {
                for s in steps {
                    if let Some(m) = s.as_object_mut() {
                        m.remove("sql");
                    }
                }
            }
        }
    }
    v
}

/// One sentence telling the agent what happens next.
fn next_step(set: &ChangeSet, decision: Option<&Decision>, applied: bool) -> String {
    match (set.status, decision) {
        (Status::Applied, _) if applied => format!(
            "Applied: the change is live. A person can undo it (change set {}).",
            set.id
        ),
        (Status::Applied, _) => "Applied.".into(),
        (Status::Proposed, _) => format!(
            "Not applied yet: a person must approve change set {} in Ochna before anything changes. \
             Tell the user, and check back with get_change_set.",
            set.id
        ),
        (Status::Rejected, Some(Decision::Refused { .. })) => {
            "Refused: nothing was changed. Fix the problems in decision.reasons and propose again."
                .into()
        }
        (Status::Rejected, _) => "Rejected by a person: nothing was changed.".into(),
        (Status::Failed, _) => {
            "Applying failed and was rolled back: nothing was changed (see error).".into()
        }
        (Status::Undone, _) => "Applied, then undone: the change was taken back.".into(),
        _ => format!("Status: {}.", set.status),
    }
}

/// A change set as shown to an agent (no inverses, no payloads beyond a
/// one-line summary per operation).
fn change_set_view(set: &ChangeSet) -> Value {
    json!({
        "id": set.id,
        "title": set.title,
        "reason": set.reason,
        "status": set.status,
        "risk": set.risk,
        "author": set.author,
        "created_at": set.created_at,
        "decided_at": set.decided_at,
        "applied_at": set.applied_at,
        "undo_of": set.undo_of,
        "error": set.error,
        "ops": set.ops.iter().map(|o| json!({
            "seq": o.seq,
            "kind": o.kind,
            "class": o.class,
            "summary": o.payload.summary(),
        })).collect::<Vec<_>>(),
    })
}

async fn changeset_error(e: ochna_changeset::ChangeSetError) -> ToolError {
    tool_error(ApiError::from(e)).await
}

/// The error REST would answer with, as the adapter's error type: code,
/// message and details are read from [`ApiError::into_response`], so MCP and
/// REST report one failure identically by construction.
async fn tool_error(e: ApiError) -> ToolError {
    let resp = e.into_response();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let err = &body["error"];
    let mut out = ToolError::new(
        status.as_u16(),
        err["code"].as_str().unwrap_or("internal_error"),
        err["message"].as_str().unwrap_or("internal error"),
    );
    if let Some(d) = err.get("details") {
        out = out.with_details(d.clone());
    }
    out
}

#[async_trait]
impl Backend for ServerBackend {
    fn snapshot(&self) -> Arc<SchemaSnapshot> {
        self.schema.snapshot()
    }

    async fn readable_fields(
        &self,
        who: &Accountability,
        collection: &str,
    ) -> Result<Option<Vec<String>>, ToolError> {
        match self.enforcer.readable_fields(who, collection) {
            Ok(f) => Ok(f),
            Err(e) => Err(tool_error(e).await),
        }
    }

    async fn read(
        &self,
        who: &Accountability,
        collection: &str,
        p: McpReadParams,
    ) -> Result<Output, ToolError> {
        let params = ReadParams {
            fields: p.fields,
            filter: p.filter,
            sort: p.sort,
            limit: p.limit,
            offset: p.offset,
            total_count: p.total_count,
            ..Default::default()
        };
        match self.enforcer.read(who, collection, params).await {
            Ok(o) => Ok(o),
            Err(e) => Err(tool_error(e).await),
        }
    }

    /// Every tool call of an agent counts against `max_tool_calls_per_day`
    /// (ADR-015); the same refusal as REST gives, `429
    /// agent_budget_exceeded`.
    async fn before_tool(&self, who: &Accountability, _tool: &str) -> Result<(), ToolError> {
        match crate::budget::consume(&self.auth, &self.audit, who, Budget::ToolCalls).await {
            Ok(()) => Ok(()),
            Err(e) => Err(tool_error(e).await),
        }
    }

    async fn propose_changes(
        &self,
        who: &Accountability,
        title: String,
        reason: String,
        ops: Vec<Value>,
    ) -> Result<Value, ToolError> {
        if who.is_anonymous() {
            return Err(ToolError::new(
                401,
                "unauthenticated",
                "proposing changes needs a credential",
            ));
        }
        let ops = ops
            .into_iter()
            .enumerate()
            .map(|(i, v)| {
                serde_json::from_value::<ChangeOp>(v).map_err(|e| {
                    ToolError::invalid_arguments(format!("ops[{i}] is not a valid operation: {e}"))
                        .with_details(json!({ "op": i }))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        // No headers here: a non-agent caller counts as a person, whose sets
        // always wait for an explicit approval.
        let author = crate::routes::change_sets::author_of(who, &axum::http::HeaderMap::new());
        // One proposal, whatever happens to it (ADR-015): the same budget as REST.
        if let Err(e) =
            crate::budget::consume(&self.auth, &self.audit, who, Budget::Proposals).await
        {
            return Err(tool_error(e).await);
        }
        let p = match self
            .changesets
            .propose(Proposal { title, reason, ops }, author)
            .await
        {
            Ok(p) => p,
            Err(e) => return Err(changeset_error(e).await),
        };
        Ok(json!({
            "id": p.change_set.id,
            "status": p.change_set.status,
            "risk": p.plan.risk,
            "applied": p.applied,
            "decision": p.decision,
            "next_step": next_step(&p.change_set, Some(&p.decision), p.applied),
            "plan": plan_preview(&p.plan),
            "change_set": change_set_view(&p.change_set),
        }))
    }

    async fn get_change_set(&self, who: &Accountability, id: Uuid) -> Result<Value, ToolError> {
        let set = match self.changesets.get(id).await {
            Ok(s) => s,
            Err(e) => return Err(changeset_error(e).await),
        };
        // The same visibility as REST: administrators, the author, approvers.
        match self.changesets.can_view(&set, who).await {
            Ok(true) => {}
            Ok(false) => return Err(ToolError::not_found("change set not found")),
            Err(e) => return Err(changeset_error(e).await),
        }
        Ok(json!({
            "change_set": change_set_view(&set),
            "decision": set.decision,
            "plan": set.plan.as_ref().map(plan_preview),
            "next_step": next_step(&set, set.decision.as_ref(), false),
        }))
    }

    async fn list_change_sets(
        &self,
        who: &Accountability,
        status: Option<String>,
        limit: u32,
    ) -> Result<Value, ToolError> {
        if who.is_anonymous() {
            return Ok(json!({ "change_sets": [] }));
        }
        let status = status
            .as_deref()
            .map(str::parse::<Status>)
            .transpose()
            .map_err(ToolError::invalid_arguments)?;
        // The same visibility as REST: an agent its own sets, a person
        // theirs and their agents', approvers and administrators all.
        let sets = match self
            .changesets
            .list_visible(
                who,
                ListFilter {
                    status,
                    limit: Some(limit),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(s) => s,
            Err(e) => return Err(changeset_error(e).await),
        };
        let items: Vec<Value> = sets
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "title": s.title,
                    "status": s.status,
                    "risk": s.risk,
                    "decision": s.decision.as_ref().map(|d| match d {
                        Decision::AutoApply => "auto_apply",
                        Decision::NeedsApproval { .. } => "needs_approval",
                        Decision::Refused { .. } => "refused",
                    }),
                    "created_at": s.created_at,
                    "applied_at": s.applied_at,
                    "undo_of": s.undo_of,
                })
            })
            .collect();
        Ok(json!({ "change_sets": items }))
    }
}

/// The routes, or nothing when MCP is disabled.
pub fn routes(state: &AppState) -> Router<AppState> {
    let options = state.mcp.as_ref().clone();
    if !options.enabled {
        return Router::new();
    }
    let backend = Arc::new(ServerBackend::new(
        state.enforcer(),
        state.schema.clone(),
        state.changesets.clone(),
        state.auth.clone(),
        state.audit.clone(),
    ));
    let service = ochna_mcp::streamable_http_service(backend, options);
    Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(state.clone(), mcp_auth))
}

/// A 401 with a `WWW-Authenticate: Bearer` challenge, which MCP clients use
/// to tell the user that a token is needed.
fn challenge(e: ApiError) -> Response {
    let mut resp = e.into_response();
    if resp.status() == StatusCode::UNAUTHORIZED {
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Bearer realm="ochna""#),
        );
    }
    resp
}

/// Authenticate like REST and hand the caller to the MCP handler through the
/// request extensions.
async fn mcp_auth(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let (mut parts, body) = req.into_parts();
    let who = match authenticate(&parts, &st).await {
        Ok(w) => w,
        Err(e) => return challenge(e),
    };
    if who.is_anonymous() && !st.mcp.allow_anonymous {
        return challenge(ApiError::Unauthenticated);
    }
    parts.extensions.insert(who);
    next.run(Request::from_parts(parts, body)).await
}

/// MCP options for the state (default: enabled, anonymous refused).
pub fn default_options() -> Arc<McpOptions> {
    Arc::new(McpOptions::default())
}
