//! Login, refresh-token rotation, API tokens, bearer verification, password
//! changes and bootstrap. See the crate README for the token lifecycle.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;

use crate::{
    accountability::Accountability,
    error::{AuthError, Result, unique_violation},
    models::{
        ADMIN_ROLE_NAME, API_TOKEN_COLUMNS, ApiTokenInfo, BootstrapOutcome, CreatedApiToken,
        NewUser, TokenPair, USER_COLUMNS, User, UserStatus,
    },
    password::{normalize_email, validate_password},
    secret::SecretString,
    service::{AuthService, revoke_all_refresh_tokens},
    session::{RefreshDecision, RefreshState, evaluate_refresh},
    tokens::{
        AGENT_TOKEN_PREFIX, API_TOKEN_PREFIX, REFRESH_TOKEN_PREFIX, api_token_display_prefix,
        generate_api_token, generate_refresh_token, hash_token, hashes_equal,
    },
};

/// Passwords longer than this are rejected before hashing (cheap DoS guard);
/// the policy maximum is far below it.
const MAX_LOGIN_PASSWORD_BYTES: usize = 1024;
/// Key used to throttle current-password guesses in `change_password`.
const CHANGE_PASSWORD_THROTTLE_IP: &str = "change-password";
/// Advisory lock key for bootstrap ('ochnaadm').
const BOOTSTRAP_LOCK_KEY: i64 = 0x6f63_686e_6161_646d;

/// Extract the token from an `Authorization: Bearer <token>` header value.
pub fn bearer_from_header(header: &str) -> Option<&str> {
    let (scheme, rest) = header.trim().split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        let t = rest.trim();
        (!t.is_empty()).then_some(t)
    } else {
        None
    }
}

/// A user joined with the flags of their role.
struct AuthRow {
    id: Uuid,
    password_hash: Option<String>,
    status: UserStatus,
    role_id: Option<Uuid>,
    admin: bool,
    app: bool,
}

impl AuthRow {
    fn from_row(row: &PgRow) -> Result<AuthRow> {
        let status: String = row.try_get("status")?;
        Ok(AuthRow {
            id: row.try_get("id")?,
            password_hash: row.try_get("password_hash")?,
            status: status.parse()?,
            role_id: row.try_get("role_id")?,
            admin: row.try_get("admin")?,
            app: row.try_get("app")?,
        })
    }

    fn accountability(&self) -> Accountability {
        Accountability::user(self.id, self.role_id, self.admin, self.app)
    }
}

const AUTH_ROW_SELECT: &str = "SELECT u.id, u.password_hash, u.status, u.role_id, \
     COALESCE(r.admin_access, false) AS admin, COALESCE(r.app_access, false) AS app \
     FROM ochna_users u LEFT JOIN ochna_roles r ON r.id = u.role_id";

async fn auth_row_by_email(conn: &mut PgConnection, email: &str) -> Result<Option<AuthRow>> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{AUTH_ROW_SELECT} WHERE u.email = $1"
    )))
    .bind(email)
    .fetch_optional(conn)
    .await?;
    row.as_ref().map(AuthRow::from_row).transpose()
}

async fn auth_row_by_id(conn: &mut PgConnection, id: Uuid) -> Result<Option<AuthRow>> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{AUTH_ROW_SELECT} WHERE u.id = $1"
    )))
    .bind(id)
    .fetch_optional(conn)
    .await?;
    row.as_ref().map(AuthRow::from_row).transpose()
}

impl AuthService {
    // ------------------------------------------------------------ login etc.

    /// Authenticate with email and password.
    ///
    /// Every failure (unknown email, wrong password, suspended or invited
    /// account, malformed input) is the same `InvalidCredentials`, takes about
    /// the same time (a dummy hash is verified for unknown accounts), and counts
    /// towards the per-(email, ip) throttle. A throttled caller gets
    /// `TooManyAttempts` without any credential check.
    pub async fn login(
        &self,
        email: &str,
        password: &str,
        ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<TokenPair> {
        let key = email.trim().to_lowercase();
        if let Err(retry_after) = self.limiter.check(&key, ip) {
            return Err(AuthError::TooManyAttempts { retry_after });
        }

        let normalized = normalize_email(email).ok();
        let row = match &normalized {
            Some(e) => {
                let mut conn = self.pool.acquire().await?;
                auth_row_by_email(&mut conn, e).await?
            }
            None => None,
        };

        let password_ok = if password.len() > MAX_LOGIN_PASSWORD_BYTES {
            self.passwords.verify_dummy("oversized").await
        } else {
            match row.as_ref().and_then(|r| r.password_hash.as_deref()) {
                Some(hash) => self.passwords.verify(password, hash).await,
                None => self.passwords.verify_dummy(password).await,
            }
        };

        let Some(row) = row.filter(|r| password_ok && r.status == UserStatus::Active) else {
            self.limiter.record_failure(&key, ip);
            return Err(AuthError::InvalidCredentials);
        };
        self.limiter.record_success(&key, ip);

        // Upgrade the stored hash if our parameters have moved on (best effort).
        if let Some(old) = row.password_hash.as_deref()
            && self.passwords.needs_rehash(old)
            && let Ok(new_hash) = self.passwords.hash(password).await
        {
            let _ = sqlx::query(
                "UPDATE ochna_users SET password_hash = $2 WHERE id = $1 AND password_hash = $3",
            )
            .bind(row.id)
            .bind(new_hash)
            .bind(old)
            .execute(&self.pool)
            .await;
        }

        sqlx::query("UPDATE ochna_users SET last_login_at = now() WHERE id = $1")
            .bind(row.id)
            .execute(&self.pool)
            .await?;

        let mut conn = self.pool.acquire().await?;
        let (refresh, _) =
            insert_refresh_token(&mut conn, &self.cfg, row.id, Uuid::new_v4(), ip, user_agent)
                .await?;
        self.token_pair(&row, refresh)
    }

    /// Exchange a refresh token for a new access + refresh token.
    ///
    /// The presented token is consumed. Presenting a token that was already
    /// consumed (or revoked) is treated as theft: every token of its family is
    /// revoked and `TokenInvalid` is returned. (Consequence: two concurrent
    /// refreshes with the same token end the session; clients must serialise
    /// their refreshes.)
    pub async fn refresh(
        &self,
        refresh_token: &str,
        ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<TokenPair> {
        if !refresh_token.starts_with(REFRESH_TOKEN_PREFIX) || refresh_token.len() > 256 {
            return Err(AuthError::TokenInvalid);
        }
        let hash = hash_token(refresh_token);
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT id, user_id, family_id, token_hash, \
                    revoked_at IS NOT NULL AS revoked, replaced_by IS NOT NULL AS replaced, \
                    expires_at <= now() AS expired \
             FROM ochna_refresh_tokens WHERE token_hash = $1 FOR UPDATE",
        )
        .bind(&hash[..])
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AuthError::TokenInvalid)?;

        let stored: Vec<u8> = row.try_get("token_hash")?;
        if !hashes_equal(&stored, &hash) {
            return Err(AuthError::TokenInvalid);
        }
        let (id, user_id, family_id): (Uuid, Uuid, Uuid) = (
            row.try_get("id")?,
            row.try_get("user_id")?,
            row.try_get("family_id")?,
        );
        let state = RefreshState {
            revoked: row.try_get("revoked")?,
            replaced: row.try_get("replaced")?,
            expired: row.try_get("expired")?,
        };

        match evaluate_refresh(state) {
            RefreshDecision::ReuseDetected => {
                sqlx::query(
                    "UPDATE ochna_refresh_tokens SET revoked_at = now() \
                     WHERE family_id = $1 AND revoked_at IS NULL",
                )
                .bind(family_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?; // the revocation must persist
                tracing::warn!(%user_id, %family_id, "refresh token reuse detected; family revoked");
                Err(AuthError::TokenInvalid)
            }
            RefreshDecision::Expired => Err(AuthError::TokenExpired),
            RefreshDecision::Rotate => {
                let user = auth_row_by_id(&mut tx, user_id).await?;
                let Some(user) = user.filter(|u| u.status == UserStatus::Active) else {
                    sqlx::query(
                        "UPDATE ochna_refresh_tokens SET revoked_at = now() \
                         WHERE family_id = $1 AND revoked_at IS NULL",
                    )
                    .bind(family_id)
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    return Err(AuthError::TokenInvalid);
                };
                let (new_secret, new_id) =
                    insert_refresh_token(&mut tx, &self.cfg, user_id, family_id, ip, user_agent)
                        .await?;
                sqlx::query(
                    "UPDATE ochna_refresh_tokens SET revoked_at = now(), replaced_by = $2 WHERE id = $1",
                )
                .bind(id)
                .bind(new_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                self.token_pair(&user, new_secret)
            }
        }
    }

    /// End a session: revokes the refresh token's whole family. Idempotent and
    /// silent about unknown tokens.
    pub async fn logout(&self, refresh_token: &str) -> Result<()> {
        if !refresh_token.starts_with(REFRESH_TOKEN_PREFIX) || refresh_token.len() > 256 {
            return Ok(());
        }
        let hash = hash_token(refresh_token);
        sqlx::query(
            "UPDATE ochna_refresh_tokens SET revoked_at = now() \
             WHERE revoked_at IS NULL AND family_id IN \
                   (SELECT family_id FROM ochna_refresh_tokens WHERE token_hash = $1)",
        )
        .bind(&hash[..])
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Revoke every refresh token (all sessions) of a user.
    pub async fn revoke_all_sessions(&self, user_id: Uuid) -> Result<u64> {
        let mut conn = self.pool.acquire().await?;
        revoke_all_refresh_tokens(&mut conn, user_id).await
    }

    /// Delete refresh tokens that expired before now. Run it periodically.
    pub async fn purge_expired_tokens(&self) -> Result<u64> {
        Ok(
            sqlx::query("DELETE FROM ochna_refresh_tokens WHERE expires_at < now()")
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }

    fn token_pair(&self, user: &AuthRow, refresh: SecretString) -> Result<TokenPair> {
        let (access, claims) = self
            .jwt
            .issue(user.id, user.role_id, user.admin, user.app)?;
        Ok(TokenPair {
            access_token: SecretString::new(access),
            refresh_token: refresh,
            expires_in: claims.exp.saturating_sub(claims.iat),
        })
    }

    // ------------------------------------------------------------ API tokens

    /// Create a static API token acting as `user_id`. The plaintext is in the
    /// result and never retrievable again; only its sha256 is stored.
    pub async fn create_api_token(
        &self,
        user_id: Uuid,
        name: &str,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<CreatedApiToken> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            return Err(AuthError::invalid("token name must be 1 to 100 characters"));
        }
        if expires_at.is_some_and(|t| t <= Utc::now()) {
            return Err(AuthError::invalid("expiry must be in the future"));
        }
        let token = generate_api_token()?;
        let hash = hash_token(token.expose());
        let prefix = api_token_display_prefix(token.expose());
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO ochna_api_tokens (user_id, name, token_hash, prefix, expires_at) \
             VALUES ($1, $2, $3, $4, $5) RETURNING {API_TOKEN_COLUMNS}"
        )))
        .bind(user_id)
        .bind(name)
        .bind(&hash[..])
        .bind(prefix)
        .bind(expires_at)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| {
            if crate::error::is_fk_violation(&e) {
                AuthError::NotFound("user")
            } else {
                e.into()
            }
        })?;
        Ok(CreatedApiToken {
            info: ApiTokenInfo::from_row(&row)?,
            token,
        })
    }

    pub async fn revoke_api_token(&self, token_id: Uuid) -> Result<()> {
        let res = sqlx::query(
            "UPDATE ochna_api_tokens SET revoked_at = COALESCE(revoked_at, now()) WHERE id = $1",
        )
        .bind(token_id)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(AuthError::NotFound("api token"));
        }
        Ok(())
    }

    pub async fn list_api_tokens(&self, user_id: Uuid) -> Result<Vec<ApiTokenInfo>> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {API_TOKEN_COLUMNS} FROM ochna_api_tokens WHERE user_id = $1 \
             ORDER BY created_at DESC"
        )))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(ApiTokenInfo::from_row)
        .collect()
    }

    // --------------------------------------------------------------- bearer

    /// Authenticate a bearer credential: an access JWT, an API token
    /// (`ochna_pat_...`) or an agent token (`ochna_agt_...`, see ADR-010). Pass the bare token, without the `Bearer ` prefix
    /// (see [`bearer_from_header`]).
    ///
    /// JWTs are verified statelessly unless `revalidate_jwt` is set: a
    /// suspended user's or demoted admin's access token remains accepted until
    /// it expires (at most `access_ttl`). API tokens are always checked against
    /// the database (revocation, expiry, user status, current role).
    pub async fn verify_bearer(&self, token: &str) -> Result<Accountability> {
        let token = token.trim();
        if token.starts_with(API_TOKEN_PREFIX) {
            return self.verify_api_token(token).await;
        }
        if token.starts_with(AGENT_TOKEN_PREFIX) {
            return self.verify_agent_token(token).await;
        }
        if token.matches('.').count() != 2 {
            return Err(AuthError::TokenInvalid);
        }
        let claims = self.jwt.verify(token)?;
        if self.cfg.revalidate_jwt {
            let mut conn = self.pool.acquire().await?;
            let user = auth_row_by_id(&mut conn, claims.sub)
                .await?
                .filter(|u| u.status == UserStatus::Active)
                .ok_or(AuthError::TokenInvalid)?;
            return Ok(user.accountability());
        }
        Ok(Accountability::user(
            claims.sub,
            claims.role,
            claims.admin,
            claims.app,
        ))
    }

    /// Like [`verify_bearer`](Self::verify_bearer), recording the client address.
    pub async fn verify_bearer_from(
        &self,
        token: &str,
        ip: Option<&str>,
    ) -> Result<Accountability> {
        Ok(self
            .verify_bearer(token)
            .await?
            .with_ip(ip.map(str::to_string)))
    }

    async fn verify_api_token(&self, token: &str) -> Result<Accountability> {
        if token.len() > 256 {
            return Err(AuthError::TokenInvalid);
        }
        let hash = hash_token(token);
        let row = sqlx::query(
            "SELECT t.id AS token_id, t.token_hash, t.revoked_at IS NOT NULL AS revoked, \
                    COALESCE(t.expires_at <= now(), false) AS expired, \
                    (t.last_used_at IS NULL OR t.last_used_at < now() - interval '1 minute') AS touch, \
                    u.id, u.password_hash, u.status, u.role_id, \
                    COALESCE(r.admin_access, false) AS admin, COALESCE(r.app_access, false) AS app \
             FROM ochna_api_tokens t \
             JOIN ochna_users u ON u.id = t.user_id \
             LEFT JOIN ochna_roles r ON r.id = u.role_id \
             WHERE t.token_hash = $1",
        )
        .bind(&hash[..])
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthError::TokenInvalid)?;

        let stored: Vec<u8> = row.try_get("token_hash")?;
        if !hashes_equal(&stored, &hash) {
            return Err(AuthError::TokenInvalid);
        }
        if row.try_get::<bool, _>("revoked")? {
            return Err(AuthError::TokenInvalid);
        }
        if row.try_get::<bool, _>("expired")? {
            return Err(AuthError::TokenExpired);
        }
        let user = AuthRow::from_row(&row)?;
        if user.status != UserStatus::Active {
            return Err(AuthError::TokenInvalid);
        }
        if row.try_get::<bool, _>("touch")? {
            let token_id: Uuid = row.try_get("token_id")?;
            // Best effort and at most once a minute per token.
            if let Err(e) =
                sqlx::query("UPDATE ochna_api_tokens SET last_used_at = now() WHERE id = $1")
                    .bind(token_id)
                    .execute(&self.pool)
                    .await
            {
                tracing::debug!(error = %e, "could not update api token last_used_at");
            }
        }
        Ok(user.accountability())
    }

    // ------------------------------------------------------------- passwords

    /// Change a password after checking the current one. Revokes ALL refresh
    /// tokens of the user (other devices must log in again).
    pub async fn change_password(
        &self,
        user_id: Uuid,
        current_password: &str,
        new_password: &str,
    ) -> Result<()> {
        let (email, hash): (String, Option<String>) =
            sqlx::query_as("SELECT email, password_hash FROM ochna_users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(AuthError::NotFound("user"))?;

        let throttle_ip = Some(CHANGE_PASSWORD_THROTTLE_IP);
        if let Err(retry_after) = self.limiter.check(&email, throttle_ip) {
            return Err(AuthError::TooManyAttempts { retry_after });
        }
        let ok = match hash.as_deref() {
            Some(h) if current_password.len() <= MAX_LOGIN_PASSWORD_BYTES => {
                self.passwords.verify(current_password, h).await
            }
            _ => {
                let capped = if current_password.len() > MAX_LOGIN_PASSWORD_BYTES {
                    "oversized"
                } else {
                    current_password
                };
                self.passwords.verify_dummy(capped).await
            }
        };
        if !ok {
            self.limiter.record_failure(&email, throttle_ip);
            return Err(AuthError::InvalidCredentials);
        }
        self.limiter.record_success(&email, throttle_ip);
        self.set_password(user_id, new_password).await
    }

    /// Set a password without knowing the old one (administrative reset or
    /// completing an invitation). Applies the password policy and revokes all
    /// refresh tokens of the user.
    pub async fn set_password(&self, user_id: Uuid, new_password: &str) -> Result<()> {
        let email: String = sqlx::query_scalar("SELECT email FROM ochna_users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(AuthError::NotFound("user"))?;
        validate_password(new_password, Some(&email))?;
        let new_hash = self.passwords.hash(new_password).await?;
        let mut tx = self.pool.begin().await?;
        // An invited user becomes active once they have a password.
        sqlx::query(
            "UPDATE ochna_users SET password_hash = $2, updated_at = now(), \
             status = CASE WHEN status = 'invited' THEN 'active' ELSE status END WHERE id = $1",
        )
        .bind(user_id)
        .bind(new_hash)
        .execute(&mut *tx)
        .await?;
        revoke_all_refresh_tokens(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(())
    }

    // -------------------------------------------------------------- bootstrap

    /// Create the built-in Administrator role and, only if the database has no
    /// users at all, the first administrator. Idempotent and safe to call at
    /// every startup and from several nodes at once (serialised by an advisory
    /// lock); once any user exists it changes nothing except re-creating a
    /// missing built-in role.
    pub async fn bootstrap_admin(&self, email: &str, password: &str) -> Result<BootstrapOutcome> {
        let email = normalize_email(email)?;

        // Cheap pre-check so a startup with existing users never pays for a hash
        // or fails on a password that is no longer relevant.
        let any_user: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM ochna_users)")
            .fetch_one(&self.pool)
            .await?;
        let hash = if any_user {
            None
        } else {
            validate_password(password, Some(&email))?;
            Some(self.passwords.hash(password).await?)
        };

        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(BOOTSTRAP_LOCK_KEY)
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "INSERT INTO ochna_roles (name, description, admin_access, app_access, is_system) \
             VALUES ($1, 'Built-in administrator role', true, true, true) \
             ON CONFLICT (lower(name)) DO NOTHING",
        )
        .bind(ADMIN_ROLE_NAME)
        .execute(&mut *tx)
        .await?;
        let admin_role_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM ochna_roles WHERE lower(name) = lower($1) AND is_system",
        )
        .bind(ADMIN_ROLE_NAME)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            AuthError::Config(
                "a non-built-in role named Administrator already exists; rename it".into(),
            )
        })?;

        let has_users: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM ochna_users)")
            .fetch_one(&mut *tx)
            .await?;
        let mut created_user = None;
        if !has_users {
            let hash = match hash {
                Some(h) => h,
                // Users disappeared between the pre-check and the lock (rare).
                None => {
                    validate_password(password, Some(&email))?;
                    self.passwords.hash(password).await?
                }
            };
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO ochna_users (email, password_hash, status, role_id) \
                 VALUES ($1, $2, 'active', $3) RETURNING {USER_COLUMNS}"
            )))
            .bind(&email)
            .bind(hash)
            .bind(admin_role_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| {
                if unique_violation(&e).is_some() {
                    AuthError::UserExists
                } else {
                    e.into()
                }
            })?;
            created_user = Some(User::from_row(&row)?);
        }
        tx.commit().await?;
        if let Some(u) = &created_user {
            tracing::info!(user_id = %u.id, "bootstrapped first administrator");
        }
        Ok(BootstrapOutcome {
            admin_role_id,
            created_user,
        })
    }

    /// Convenience used by tests and tooling: create a user with the built-in
    /// administrator role.
    pub async fn create_admin_user(&self, email: &str, password: &str) -> Result<User> {
        let role = self.bootstrap_admin_role().await?;
        self.create_user(NewUser::new(email, password).with_role(role))
            .await
    }

    /// Ensure the built-in Administrator role exists and return its id.
    pub async fn bootstrap_admin_role(&self) -> Result<Uuid> {
        sqlx::query(
            "INSERT INTO ochna_roles (name, description, admin_access, app_access, is_system) \
             VALUES ($1, 'Built-in administrator role', true, true, true) \
             ON CONFLICT (lower(name)) DO NOTHING",
        )
        .bind(ADMIN_ROLE_NAME)
        .execute(&self.pool)
        .await?;
        sqlx::query_scalar("SELECT id FROM ochna_roles WHERE lower(name) = lower($1) AND is_system")
            .bind(ADMIN_ROLE_NAME)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AuthError::Config("a non-built-in Administrator role exists".into()))
    }
}

/// Insert a new refresh token row and return its secret and id.
async fn insert_refresh_token(
    conn: &mut PgConnection,
    cfg: &crate::config::AuthConfig,
    user_id: Uuid,
    family_id: Uuid,
    ip: Option<&str>,
    user_agent: Option<&str>,
) -> Result<(SecretString, Uuid)> {
    let secret = generate_refresh_token()?;
    let hash = hash_token(secret.expose());
    let id = Uuid::new_v4();
    let ttl_secs = cfg.refresh_ttl.as_secs_f64();
    sqlx::query(
        "INSERT INTO ochna_refresh_tokens \
         (id, user_id, token_hash, family_id, expires_at, user_agent, ip) \
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5), $6, $7)",
    )
    .bind(id)
    .bind(user_id)
    .bind(&hash[..])
    .bind(family_id)
    .bind(ttl_secs)
    .bind(user_agent.map(|s| truncate(s, 512)))
    .bind(ip.map(|s| truncate(s, 64)))
    .execute(conn)
    .await?;
    Ok((secret, id))
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_header_parsing() {
        assert_eq!(bearer_from_header("Bearer abc"), Some("abc"));
        assert_eq!(bearer_from_header("bearer   abc "), Some("abc"));
        assert_eq!(bearer_from_header("BEARER abc"), Some("abc"));
        assert_eq!(bearer_from_header("Basic abc"), None);
        assert_eq!(bearer_from_header("Bearer"), None);
        assert_eq!(bearer_from_header("Bearer "), None);
        assert_eq!(bearer_from_header(""), None);
    }
}
