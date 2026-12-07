//! Typed errors with stable, machine-readable codes.
//!
//! The `Display` text of every variant is safe to show to an end user: it never
//! contains secrets, hashes, SQL or information that distinguishes "unknown
//! user" from "wrong password". Underlying causes (database errors etc.) stay
//! reachable through [`std::error::Error::source`] for server-side logging only.

use std::time::Duration;

/// Result alias for this crate.
pub type Result<T, E = AuthError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Wrong email or password, unknown user, or a user that may not log in.
    /// Deliberately indistinguishable between these cases.
    #[error("invalid email or password")]
    InvalidCredentials,

    /// A JWT, API token or refresh token is past its expiry.
    #[error("token expired")]
    TokenExpired,

    /// A token is malformed, tampered with, revoked, unknown, already used, or
    /// belongs to a user that may no longer act.
    #[error("token invalid")]
    TokenInvalid,

    /// The caller is authenticated but not allowed to do this.
    #[error("forbidden")]
    Forbidden,

    /// Too many failed logins for this email/IP; retry after the given time.
    #[error("too many failed attempts; retry in {} seconds", retry_after.as_secs().max(1))]
    TooManyAttempts { retry_after: Duration },

    #[error("a user with this email already exists")]
    UserExists,

    #[error("a role with this name already exists")]
    RoleExists,

    /// The role still has users assigned (or is a protected built-in role).
    #[error("role is in use and cannot be deleted")]
    RoleInUse,

    /// More than one permission for the same (role, collection, action).
    #[error("duplicate permission for the same role, collection and action")]
    DuplicatePermission,

    #[error("weak password: {0}")]
    WeakPassword(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// The referenced entity does not exist (`"user"`, `"role"`, ...).
    #[error("{0} not found")]
    NotFound(&'static str),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("auth migration failed: {0}")]
    Migration(String),

    /// Database failure. The cause is NOT part of the display text.
    #[error("internal error")]
    Database(#[source] sqlx::Error),

    #[error("internal error")]
    Internal(String),
}

impl AuthError {
    /// Stable machine-readable code, part of the public API contract.
    pub fn code(&self) -> &'static str {
        match self {
            AuthError::InvalidCredentials => "invalid_credentials",
            AuthError::TokenExpired => "token_expired",
            AuthError::TokenInvalid => "token_invalid",
            AuthError::Forbidden => "forbidden",
            AuthError::TooManyAttempts { .. } => "too_many_attempts",
            AuthError::UserExists => "user_exists",
            AuthError::RoleExists => "role_exists",
            AuthError::RoleInUse => "role_in_use",
            AuthError::DuplicatePermission => "duplicate_permission",
            AuthError::WeakPassword(_) => "weak_password",
            AuthError::InvalidInput(_) => "invalid_input",
            AuthError::NotFound(_) => "not_found",
            AuthError::Config(_) => "configuration_error",
            AuthError::Migration(_) => "migration_failed",
            AuthError::Database(_) => "internal_error",
            AuthError::Internal(_) => "internal_error",
        }
    }

    /// Suggested HTTP status for transport layers.
    pub fn http_status(&self) -> u16 {
        match self {
            AuthError::InvalidCredentials | AuthError::TokenExpired | AuthError::TokenInvalid => {
                401
            }
            AuthError::Forbidden => 403,
            AuthError::TooManyAttempts { .. } => 429,
            AuthError::UserExists
            | AuthError::RoleExists
            | AuthError::RoleInUse
            | AuthError::DuplicatePermission => 409,
            AuthError::WeakPassword(_) | AuthError::InvalidInput(_) => 422,
            AuthError::NotFound(_) => 404,
            AuthError::Config(_)
            | AuthError::Migration(_)
            | AuthError::Database(_)
            | AuthError::Internal(_) => 500,
        }
    }

    pub(crate) fn invalid(msg: impl Into<String>) -> Self {
        AuthError::InvalidInput(msg.into())
    }

    pub(crate) fn internal(msg: impl Into<String>) -> Self {
        AuthError::Internal(msg.into())
    }
}

impl From<sqlx::Error> for AuthError {
    fn from(err: sqlx::Error) -> Self {
        AuthError::Database(err)
    }
}

/// Name of the violated constraint if `err` is a unique violation (23505).
pub(crate) fn unique_violation(err: &sqlx::Error) -> Option<String> {
    match err {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => {
            Some(db.constraint().unwrap_or_default().to_string())
        }
        _ => None,
    }
}

/// Foreign key violation (23503).
pub(crate) fn is_fk_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23503"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable() {
        assert_eq!(AuthError::InvalidCredentials.code(), "invalid_credentials");
        assert_eq!(AuthError::TokenExpired.code(), "token_expired");
        assert_eq!(AuthError::TokenInvalid.code(), "token_invalid");
        assert_eq!(AuthError::Forbidden.code(), "forbidden");
        assert_eq!(AuthError::UserExists.code(), "user_exists");
        assert_eq!(AuthError::WeakPassword("x".into()).code(), "weak_password");
        assert_eq!(
            AuthError::TooManyAttempts {
                retry_after: Duration::from_secs(3)
            }
            .code(),
            "too_many_attempts"
        );
    }

    #[test]
    fn database_errors_do_not_leak_in_display() {
        let e = AuthError::Database(sqlx::Error::RowNotFound);
        assert_eq!(e.to_string(), "internal error");
        assert_eq!(e.http_status(), 500);
        assert!(std::error::Error::source(&e).is_some());
    }

    #[test]
    fn statuses() {
        assert_eq!(AuthError::InvalidCredentials.http_status(), 401);
        assert_eq!(AuthError::Forbidden.http_status(), 403);
        assert_eq!(AuthError::UserExists.http_status(), 409);
    }
}
