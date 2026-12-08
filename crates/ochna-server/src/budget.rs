//! Agent budgets at the edge (ADR-015): REST and MCP both call
//! [`consume`], so a budget means the same on every protocol.

use axum::http::StatusCode;
use ochna_audit::{ActivityRecord, Actor, AuditService, actions};
use ochna_auth::{Accountability, AuthService, Budget, BudgetOutcome, BudgetUse};
use serde_json::json;

use crate::error::ApiError;

/// The pseudo collection under which budget refusals are keyed (`item` = the
/// agent id).
pub const AGENT_COLLECTION: &str = "$agents";

/// The refusal as REST and MCP show it: `429 agent_budget_exceeded`, with the
/// budget, its limit, today's use and the reset time in `details`.
pub fn exceeded_error(u: &BudgetUse) -> ApiError {
    let what = match u.budget {
        Budget::Proposals => "change set proposals",
        Budget::ToolCalls => "tool calls",
    };
    let limit = u.limit.unwrap_or(0);
    let retry_after = (u.resets_at - chrono::Utc::now()).num_seconds().max(1);
    ApiError::http(
        StatusCode::TOO_MANY_REQUESTS,
        "agent_budget_exceeded",
        format!(
            "this agent has used its daily budget of {limit} {what} ({}); it resets at {}",
            u.budget.field(),
            u.resets_at.to_rfc3339()
        ),
    )
    .with_details(json!({
        "budget": u.budget.field(),
        "limit": u.limit,
        "used": u.used,
        "resets_at": u.resets_at,
        "retry_after": retry_after,
    }))
}

/// Count one use of `budget` when `who` is an agent (people and API tokens
/// have no budget). Refusals are written to the activity log.
pub async fn consume(
    auth: &AuthService,
    audit: &AuditService,
    who: &Accountability,
    budget: Budget,
) -> Result<(), ApiError> {
    let Some(agent) = who.agent_id else {
        return Ok(());
    };
    match auth.consume_agent_budget(agent, budget).await? {
        BudgetOutcome::Granted(_) => Ok(()),
        BudgetOutcome::Exceeded(u) => {
            // The first refusal of the day, then every 100th: a runaway agent
            // must not fill the log.
            if u.denied_today == 1 || u.denied_today % 100 == 0 {
                let activity = ActivityRecord::new(
                    Actor::from_accountability(who),
                    actions::AGENT_BUDGET_EXCEEDED,
                )
                .item(AGENT_COLLECTION, agent.to_string())
                .ip(who.ip.clone())
                .summary(json!({
                    "budget": u.budget.field(),
                    "limit": u.limit,
                    "used": u.used,
                    "denied_today": u.denied_today,
                }));
                let logged = async {
                    let mut tx = audit.pool().begin().await?;
                    audit.record(&mut tx, activity, None).await?;
                    tx.commit().await.map_err(ochna_audit::AuditError::from)
                }
                .await;
                if let Err(e) = logged {
                    tracing::warn!(error = %e, "could not record the budget refusal");
                }
            }
            Err(exceeded_error(&u))
        }
    }
}
