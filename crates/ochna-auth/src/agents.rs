//! Agents (ADR-010): principals that act on behalf of an owner, with their
//! own permission cap, autonomy level and short-lived tokens.
//!
//! * An agent token (`ochna_agt_...`) is checked against the database on
//!   every request, like an API token: revoking it, pausing the agent,
//!   suspending or deleting the owner, or changing the owner's or cap role
//!   all take effect on the next request. Permission edits reach every node
//!   through the existing `NOTIFY ochna_auth` reload.
//! * The resulting [`Accountability`] carries the owner as `user_id` /
//!   `role_id` and the agent in `agent_id`, `on_behalf_of`, `autonomy` and
//!   `agent_cap`; [`crate::PolicySnapshot::resolve`] intersects the two roles.

use chrono::{DateTime, Utc};
use sqlx::Row;
use uuid::Uuid;

use crate::{
    accountability::{Accountability, AgentCap, AutonomyLevel},
    error::{AuthError, Result, is_fk_violation},
    models::{
        AGENT_COLUMNS, AGENT_TOKEN_COLUMNS, Agent, AgentStatus, AgentTokenInfo, AgentUpdate,
        CreatedAgentToken, NewAgent, UserStatus,
    },
    service::AuthService,
    tokens::{
        AGENT_TOKEN_PREFIX, agent_token_display_prefix, generate_agent_token, hash_token,
        hashes_equal,
    },
};

/// Map a foreign-key violation on `ochna_agents` to the missing entity.
fn map_agent_write_error(e: sqlx::Error) -> AuthError {
    if is_fk_violation(&e) {
        let constraint = e
            .as_database_error()
            .and_then(|d| d.constraint())
            .unwrap_or_default()
            .to_string();
        if constraint.contains("cap_role") {
            AuthError::NotFound("role")
        } else {
            AuthError::NotFound("user")
        }
    } else {
        e.into()
    }
}

fn validate_agent_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AuthError::invalid("agent name must be 1 to 100 characters"));
    }
    if name.chars().any(char::is_control) {
        return Err(AuthError::invalid("agent name contains control characters"));
    }
    Ok(name.to_string())
}

fn validate_description(d: &str) -> Result<String> {
    let d = d.trim();
    if d.chars().count() > 2000 {
        return Err(AuthError::invalid(
            "agent description must be at most 2000 characters",
        ));
    }
    Ok(d.to_string())
}

fn validate_budgets(runs: Option<i32>, tokens: Option<i64>, calls: Option<i32>) -> Result<()> {
    if runs.is_some_and(|v| v < 0) || tokens.is_some_and(|v| v < 0) || calls.is_some_and(|v| v < 0)
    {
        return Err(AuthError::invalid("budgets must not be negative"));
    }
    Ok(())
}

impl AuthService {
    // ----------------------------------------------------------------- agents

    pub async fn create_agent(&self, new: NewAgent) -> Result<Agent> {
        let name = validate_agent_name(&new.name)?;
        let description = validate_description(&new.description)?;
        validate_budgets(
            new.max_runs_per_day,
            new.max_tokens_per_day,
            new.max_tool_calls_per_day,
        )?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO ochna_agents (name, description, owner_user_id, autonomy_level, \
             cap_role_id, max_runs_per_day, max_tokens_per_day, max_tool_calls_per_day) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING {AGENT_COLUMNS}"
        )))
        .bind(&name)
        .bind(&description)
        .bind(new.owner_user_id)
        .bind(new.autonomy_level.as_str())
        .bind(new.cap_role_id)
        .bind(new.max_runs_per_day)
        .bind(new.max_tokens_per_day)
        .bind(new.max_tool_calls_per_day)
        .fetch_one(&self.pool)
        .await
        .map_err(map_agent_write_error)?;
        Agent::from_row(&row)
    }

    pub async fn update_agent(&self, id: Uuid, upd: AgentUpdate) -> Result<Agent> {
        let name = upd.name.as_deref().map(validate_agent_name).transpose()?;
        let description = upd
            .description
            .as_deref()
            .map(validate_description)
            .transpose()?;
        validate_budgets(
            upd.max_runs_per_day.flatten(),
            upd.max_tokens_per_day.flatten(),
            upd.max_tool_calls_per_day.flatten(),
        )?;
        let (set_cap, cap) = split(upd.cap_role_id);
        let (set_runs, runs) = split(upd.max_runs_per_day);
        let (set_tokens, tokens) = split(upd.max_tokens_per_day);
        let (set_calls, calls) = split(upd.max_tool_calls_per_day);
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE ochna_agents SET name = COALESCE($2, name), \
             description = COALESCE($3, description), \
             owner_user_id = COALESCE($4, owner_user_id), \
             status = COALESCE($5, status), \
             autonomy_level = COALESCE($6, autonomy_level), \
             cap_role_id = CASE WHEN $7 THEN $8 ELSE cap_role_id END, \
             max_runs_per_day = CASE WHEN $9 THEN $10 ELSE max_runs_per_day END, \
             max_tokens_per_day = CASE WHEN $11 THEN $12 ELSE max_tokens_per_day END, \
             max_tool_calls_per_day = CASE WHEN $13 THEN $14 ELSE max_tool_calls_per_day END, \
             updated_at = now() \
             WHERE id = $1 RETURNING {AGENT_COLUMNS}"
        )))
        .bind(id)
        .bind(name)
        .bind(description)
        .bind(upd.owner_user_id)
        .bind(upd.status.map(AgentStatus::as_str))
        .bind(upd.autonomy_level.map(AutonomyLevel::as_str))
        .bind(set_cap)
        .bind(cap)
        .bind(set_runs)
        .bind(runs)
        .bind(set_tokens)
        .bind(tokens)
        .bind(set_calls)
        .bind(calls)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_agent_write_error)?
        .ok_or(AuthError::NotFound("agent"))?;
        Agent::from_row(&row)
    }

    /// Pause an agent: its tokens are refused (403) from the next request on.
    pub async fn pause_agent(&self, id: Uuid) -> Result<Agent> {
        self.set_agent_status(id, AgentStatus::Paused).await
    }

    pub async fn resume_agent(&self, id: Uuid) -> Result<Agent> {
        self.set_agent_status(id, AgentStatus::Active).await
    }

    async fn set_agent_status(&self, id: Uuid, status: AgentStatus) -> Result<Agent> {
        self.update_agent(
            id,
            AgentUpdate {
                status: Some(status),
                ..Default::default()
            },
        )
        .await
    }

    /// Delete an agent and all its tokens.
    pub async fn delete_agent(&self, id: Uuid) -> Result<()> {
        let res = sqlx::query("DELETE FROM ochna_agents WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(AuthError::NotFound("agent"));
        }
        Ok(())
    }

    pub async fn get_agent(&self, id: Uuid) -> Result<Agent> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM ochna_agents WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthError::NotFound("agent"))?;
        Agent::from_row(&row)
    }

    /// All agents, or those of one owner.
    pub async fn list_agents(&self, owner: Option<Uuid>) -> Result<Vec<Agent>> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_COLUMNS} FROM ochna_agents \
             WHERE $1::uuid IS NULL OR owner_user_id = $1 ORDER BY lower(name), created_at"
        )))
        .bind(owner)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(Agent::from_row)
        .collect()
    }

    // ---------------------------------------------------------- agent tokens

    /// Create a token for an agent. Without `expires_at` it expires after
    /// [`AuthConfig::agent_token_ttl`](crate::AuthConfig::agent_token_ttl)
    /// (24 hours by default). The plaintext is returned once; only its sha256
    /// is stored.
    pub async fn create_agent_token(
        &self,
        agent_id: Uuid,
        name: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<CreatedAgentToken> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            return Err(AuthError::invalid("token name must be 1 to 100 characters"));
        }
        let now = Utc::now();
        if expires_at.is_some_and(|t| t <= now) {
            return Err(AuthError::invalid("expiry must be in the future"));
        }
        let ttl = chrono::Duration::from_std(self.cfg.agent_token_ttl)
            .map_err(|_| AuthError::Config("agent token ttl is too large".into()))?;
        let expires_at = expires_at.unwrap_or(now + ttl);
        let token = generate_agent_token()?;
        let hash = hash_token(token.expose());
        let prefix = agent_token_display_prefix(token.expose());
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO ochna_agent_tokens (agent_id, name, token_hash, prefix, expires_at) \
             VALUES ($1, $2, $3, $4, $5) RETURNING {AGENT_TOKEN_COLUMNS}"
        )))
        .bind(agent_id)
        .bind(name)
        .bind(&hash[..])
        .bind(prefix)
        .bind(expires_at)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| {
            if is_fk_violation(&e) {
                AuthError::NotFound("agent")
            } else {
                e.into()
            }
        })?;
        Ok(CreatedAgentToken {
            info: AgentTokenInfo::from_row(&row)?,
            token,
        })
    }

    /// Revoke one token of an agent (idempotent). Effective on the next request.
    pub async fn revoke_agent_token(&self, agent_id: Uuid, token_id: Uuid) -> Result<()> {
        let res = sqlx::query(
            "UPDATE ochna_agent_tokens SET revoked_at = COALESCE(revoked_at, now()) \
             WHERE id = $1 AND agent_id = $2",
        )
        .bind(token_id)
        .bind(agent_id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(AuthError::NotFound("agent token"));
        }
        Ok(())
    }

    pub async fn list_agent_tokens(&self, agent_id: Uuid) -> Result<Vec<AgentTokenInfo>> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_TOKEN_COLUMNS} FROM ochna_agent_tokens WHERE agent_id = $1 \
             ORDER BY created_at DESC"
        )))
        .bind(agent_id)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(AgentTokenInfo::from_row)
        .collect()
    }

    /// Verify an `ochna_agt_...` token against the current database state.
    ///
    /// * unknown or revoked token, or owner not active: `TokenInvalid` (401);
    /// * expired token: `TokenExpired` (401);
    /// * paused agent: `Forbidden` (403).
    pub(crate) async fn verify_agent_token(&self, token: &str) -> Result<Accountability> {
        if !token.starts_with(AGENT_TOKEN_PREFIX) || token.len() > 256 {
            return Err(AuthError::TokenInvalid);
        }
        let hash = hash_token(token);
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT t.id AS token_id, t.token_hash, t.revoked_at IS NOT NULL AS revoked, \
                    COALESCE(t.expires_at <= now(), false) AS expired, \
                    (t.last_used_at IS NULL OR t.last_used_at < now() - interval '1 minute') AS touch, \
                    {AGENT_ACCOUNTABILITY_COLUMNS} \
             FROM ochna_agent_tokens t \
             JOIN ochna_agents a ON a.id = t.agent_id \
             {AGENT_ACCOUNTABILITY_JOINS} \
             WHERE t.token_hash = $1"
        )))
        .bind(&hash[..])
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthError::TokenInvalid)?;

        let stored: Vec<u8> = row.try_get("token_hash")?;
        if !hashes_equal(&stored, &hash) || row.try_get::<bool, _>("revoked")? {
            return Err(AuthError::TokenInvalid);
        }
        if row.try_get::<bool, _>("expired")? {
            return Err(AuthError::TokenExpired);
        }
        let who = agent_accountability_from_row(&row, AuthError::TokenInvalid)?;
        if row.try_get::<bool, _>("touch")? {
            let token_id: Uuid = row.try_get("token_id")?;
            if let Err(e) =
                sqlx::query("UPDATE ochna_agent_tokens SET last_used_at = now() WHERE id = $1")
                    .bind(token_id)
                    .execute(&self.pool)
                    .await
            {
                tracing::debug!(error = %e, "could not update agent token last_used_at");
            }
        }
        Ok(who)
    }

    /// The accountability an agent acts with right now, without a token: the
    /// same resolution as a verified agent token (owner's role intersected
    /// with the cap role, autonomy level from the account), re-read from the
    /// database. Used where an agent's earlier request is carried out later,
    /// such as applying a change set the agent proposed.
    ///
    /// * unknown agent: `NotFound("agent")`;
    /// * owner not active, or paused agent: `Forbidden`.
    pub async fn agent_accountability(&self, agent_id: Uuid) -> Result<Accountability> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {AGENT_ACCOUNTABILITY_COLUMNS} FROM ochna_agents a \
             {AGENT_ACCOUNTABILITY_JOINS} WHERE a.id = $1"
        )))
        .bind(agent_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthError::NotFound("agent"))?;
        agent_accountability_from_row(&row, AuthError::Forbidden)
    }
}

/// Columns read by [`agent_accountability_from_row`] (`a` = the agent).
const AGENT_ACCOUNTABILITY_COLUMNS: &str = "a.id AS agent_id, a.status AS agent_status, \
     a.autonomy_level, a.cap_role_id, \
     COALESCE(c.admin_access, false) AS cap_admin, COALESCE(c.app_access, false) AS cap_app, \
     u.id AS owner_id, u.status AS owner_status, u.role_id, \
     COALESCE(r.admin_access, false) AS owner_admin, COALESCE(r.app_access, false) AS owner_app";

const AGENT_ACCOUNTABILITY_JOINS: &str = "JOIN ochna_users u ON u.id = a.owner_user_id \
     LEFT JOIN ochna_roles r ON r.id = u.role_id \
     LEFT JOIN ochna_roles c ON c.id = a.cap_role_id";

/// Build an agent's [`Accountability`] from a row with
/// [`AGENT_ACCOUNTABILITY_COLUMNS`]. An inactive owner gives `owner_inactive`,
/// a paused agent `Forbidden`.
fn agent_accountability_from_row(
    row: &sqlx::postgres::PgRow,
    owner_inactive: AuthError,
) -> Result<Accountability> {
    let owner_status: UserStatus = row.try_get::<String, _>("owner_status")?.parse()?;
    if owner_status != UserStatus::Active {
        return Err(owner_inactive);
    }
    let agent_status: AgentStatus = row.try_get::<String, _>("agent_status")?.parse()?;
    if agent_status != AgentStatus::Active {
        return Err(AuthError::Forbidden);
    }
    let owner_id: Uuid = row.try_get("owner_id")?;
    let cap_role_id: Option<Uuid> = row.try_get("cap_role_id")?;
    let owner_admin: bool = row.try_get("owner_admin")?;
    let owner_app: bool = row.try_get("owner_app")?;
    let cap_admin: bool = row.try_get("cap_admin")?;
    let cap_app: bool = row.try_get("cap_app")?;
    let cap = AgentCap {
        owner_admin,
        cap_role_id,
        cap_admin: cap_role_id.is_some() && cap_admin,
    };
    // Admin only when both roles are admin roles (never through the owner alone).
    let admin = owner_admin && cap.cap_admin;
    let app_access = (owner_admin || owner_app) && (cap_role_id.is_none() || cap_admin || cap_app);
    let autonomy: AutonomyLevel = row.try_get::<String, _>("autonomy_level")?.parse()?;
    Ok(Accountability {
        user_id: owner_id,
        role_id: row.try_get("role_id")?,
        admin,
        app_access,
        ip: None,
        agent_id: Some(row.try_get("agent_id")?),
        on_behalf_of: Some(owner_id),
        autonomy: Some(autonomy),
        agent_cap: Some(cap),
    })
}

fn split<T>(v: Option<Option<T>>) -> (bool, Option<T>) {
    match v {
        Some(inner) => (true, inner),
        None => (false, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_and_budget_rules() {
        assert_eq!(validate_agent_name("  Bot ").unwrap(), "Bot");
        assert!(validate_agent_name(" ").is_err());
        assert!(validate_agent_name(&"x".repeat(101)).is_err());
        assert!(validate_agent_name("a\tb").is_err());
        assert!(validate_description(&"d".repeat(2001)).is_err());
        assert!(validate_budgets(Some(0), Some(0), Some(0)).is_ok());
        assert!(validate_budgets(Some(-1), None, None).is_err());
        assert!(validate_budgets(None, Some(-1), None).is_err());
        assert!(validate_budgets(None, None, Some(-1)).is_err());
    }
}
