//! Daily agent budgets (ADR-015): atomic per-agent, per-UTC-day counters.
//!
//! Two budgets are enforced, both configured on the agent:
//!
//! * `max_runs_per_day`: change set proposals (`POST /change-sets`,
//!   `POST /change-sets/{id}/undo`, the MCP tool `propose_changes`); one run is
//!   one proposal, whatever its outcome;
//! * `max_tool_calls_per_day`: MCP `tools/call` requests of any tool.
//!
//! `max_tokens_per_day` is stored but not enforced: model tokens are spent in
//! the agent's own runtime, where Ochna cannot see them.
//!
//! A counter is one row per agent and UTC day, updated with a single
//! `INSERT ... ON CONFLICT DO UPDATE ... WHERE used < limit`: the row lock
//! serialises concurrent callers, so the limit is exact. A new day is a new
//! row: counters "reset" at 00:00 UTC without a job.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use crate::{
    error::{AuthError, Result},
    service::AuthService,
};

/// What is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Budget {
    /// Change set proposals (`max_runs_per_day`).
    Proposals,
    /// MCP tool calls (`max_tool_calls_per_day`).
    ToolCalls,
}

impl Budget {
    /// The name of the agent field that configures this budget.
    pub fn field(self) -> &'static str {
        match self {
            Budget::Proposals => "max_runs_per_day",
            Budget::ToolCalls => "max_tool_calls_per_day",
        }
    }

    fn limit_column(self) -> &'static str {
        self.field()
    }

    fn used_column(self) -> &'static str {
        match self {
            Budget::Proposals => "proposals",
            Budget::ToolCalls => "tool_calls",
        }
    }

    fn denied_column(self) -> &'static str {
        match self {
            Budget::Proposals => "proposals_denied",
            Budget::ToolCalls => "tool_calls_denied",
        }
    }
}

/// One budget after a [`AuthService::consume_agent_budget`] call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BudgetUse {
    pub budget: Budget,
    /// The agent's limit; `None` = unlimited.
    pub limit: Option<i64>,
    /// Used today, this call included when it was granted.
    pub used: i64,
    /// Calls refused today because the budget was spent (this one included
    /// when it was refused).
    pub denied_today: i64,
    pub resets_at: DateTime<Utc>,
}

/// The answer to [`AuthService::consume_agent_budget`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetOutcome {
    Granted(BudgetUse),
    Exceeded(BudgetUse),
}

/// An agent's usage today, for the admin endpoints and the agent panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentUsage {
    /// The UTC day the counters are for.
    pub day: NaiveDate,
    pub resets_at: DateTime<Utc>,
    pub proposals: i64,
    pub tool_calls: i64,
    pub proposals_denied: i64,
    pub tool_calls_denied: i64,
}

/// 00:00 UTC of the day after `now`.
pub fn next_reset(now: DateTime<Utc>) -> DateTime<Utc> {
    let tomorrow = now.date_naive().succ_opt().unwrap_or(now.date_naive());
    tomorrow.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc()
}

impl AgentUsage {
    fn empty(now: DateTime<Utc>) -> Self {
        AgentUsage {
            day: now.date_naive(),
            resets_at: next_reset(now),
            proposals: 0,
            tool_calls: 0,
            proposals_denied: 0,
            tool_calls_denied: 0,
        }
    }
}

impl AuthService {
    /// Count one use of `budget` for `agent_id`, atomically, unless today's
    /// limit is already spent. Refusals are counted too (`denied_today`).
    /// `NotFound("agent")` for an unknown agent.
    pub async fn consume_agent_budget(
        &self,
        agent_id: Uuid,
        budget: Budget,
    ) -> Result<BudgetOutcome> {
        let (limit_col, used, denied) = (
            budget.limit_column(),
            budget.used_column(),
            budget.denied_column(),
        );
        // `a` is the agent (its limit), `d` the UTC day. The upsert's WHERE
        // is evaluated under the row lock against the latest row version.
        let sql = format!(
            "WITH a AS (SELECT {limit_col}::bigint AS lim FROM ochna_agents WHERE id = $1), \
                  d AS (SELECT (now() AT TIME ZONE 'UTC')::date AS day), \
                  ins AS ( \
                    INSERT INTO ochna_agent_usage (agent_id, day, {used}) \
                    SELECT $1::uuid, d.day, 1 FROM a, d WHERE a.lim IS NULL OR a.lim >= 1 \
                    ON CONFLICT (agent_id, day) DO UPDATE \
                       SET {used} = ochna_agent_usage.{used} + 1 \
                       WHERE (SELECT lim FROM a) IS NULL \
                          OR ochna_agent_usage.{used} < (SELECT lim FROM a) \
                    RETURNING {used}::bigint AS used, {denied}::bigint AS denied) \
             SELECT (SELECT count(*) FROM a) AS found, (SELECT lim FROM a) AS lim, \
                    (SELECT used FROM ins) AS used, (SELECT denied FROM ins) AS denied"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(agent_id)
            .fetch_one(self.pool())
            .await?;
        if row.try_get::<i64, _>("found")? == 0 {
            return Err(AuthError::NotFound("agent"));
        }
        let limit: Option<i64> = row.try_get("lim")?;
        let resets_at = next_reset(Utc::now());
        if let Some(used) = row.try_get::<Option<i64>, _>("used")? {
            return Ok(BudgetOutcome::Granted(BudgetUse {
                budget,
                limit,
                used,
                denied_today: row.try_get::<Option<i64>, _>("denied")?.unwrap_or(0),
                resets_at,
            }));
        }
        // Spent: count the refusal and report today's numbers.
        let sql = format!(
            "INSERT INTO ochna_agent_usage (agent_id, day, {denied}) \
             VALUES ($1, (now() AT TIME ZONE 'UTC')::date, 1) \
             ON CONFLICT (agent_id, day) DO UPDATE \
                SET {denied} = ochna_agent_usage.{denied} + 1 \
             RETURNING {used}::bigint AS used, {denied}::bigint AS denied"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(agent_id)
            .fetch_one(self.pool())
            .await?;
        Ok(BudgetOutcome::Exceeded(BudgetUse {
            budget,
            limit,
            used: row.try_get("used")?,
            denied_today: row.try_get("denied")?,
            resets_at,
        }))
    }

    /// Today's usage of each agent in `ids` (zeros for an agent that has not
    /// used anything today).
    pub async fn agent_usage(&self, ids: &[Uuid]) -> Result<HashMap<Uuid, AgentUsage>> {
        let now = Utc::now();
        let rows = sqlx::query(
            "SELECT agent_id, day, proposals, tool_calls, proposals_denied, tool_calls_denied \
             FROM ochna_agent_usage \
             WHERE agent_id = ANY($1) AND day = (now() AT TIME ZONE 'UTC')::date",
        )
        .bind(ids)
        .fetch_all(self.pool())
        .await?;
        let mut out: HashMap<Uuid, AgentUsage> =
            ids.iter().map(|id| (*id, AgentUsage::empty(now))).collect();
        for r in rows {
            let id: Uuid = r.try_get("agent_id")?;
            out.insert(
                id,
                AgentUsage {
                    day: r.try_get("day")?,
                    resets_at: next_reset(now),
                    proposals: i64::from(r.try_get::<i32, _>("proposals")?),
                    tool_calls: i64::from(r.try_get::<i32, _>("tool_calls")?),
                    proposals_denied: i64::from(r.try_get::<i32, _>("proposals_denied")?),
                    tool_calls_denied: i64::from(r.try_get::<i32, _>("tool_calls_denied")?),
                },
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reset_is_the_next_utc_midnight() {
        let now: DateTime<Utc> = "2026-12-08T23:59:59Z".parse().unwrap();
        assert_eq!(next_reset(now).to_rfc3339(), "2026-12-09T00:00:00+00:00");
        let now: DateTime<Utc> = "2026-12-31T00:00:00Z".parse().unwrap();
        assert_eq!(next_reset(now).to_rfc3339(), "2027-01-01T00:00:00+00:00");
    }

    #[test]
    fn budgets_name_their_agent_field() {
        assert_eq!(Budget::Proposals.field(), "max_runs_per_day");
        assert_eq!(Budget::ToolCalls.field(), "max_tool_calls_per_day");
    }
}
