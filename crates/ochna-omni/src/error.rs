//! Errors of the engine. Messages are safe to show to API clients: they never
//! contain credentials.

use thiserror::Error;

pub type Result<T, E = OmniError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum OmniError {
    /// The input is wrong (422).
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(&'static str),
    /// The object is in a state that does not allow this (409).
    #[error("{0}")]
    Conflict(String),
    /// The caller may not do this (403).
    #[error("{0}")]
    Forbidden(String),
    /// The platform refused the credentials during validation (422).
    #[error("{0}")]
    Credentials(String),
    /// The platform could not be reached or answered badly during a
    /// synchronous check (502).
    #[error("{0}")]
    Platform(String),
    /// The vault is not usable (wrong or missing key).
    #[error("{0}")]
    Vault(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("activity log: {0}")]
    Audit(#[from] ochna_audit::AuditError),
    #[error("{0}")]
    Internal(String),
}

impl OmniError {
    pub fn invalid(m: impl Into<String>) -> Self {
        OmniError::Invalid(m.into())
    }
    pub fn conflict(m: impl Into<String>) -> Self {
        OmniError::Conflict(m.into())
    }

    /// Stable, machine readable code for API responses.
    pub fn code(&self) -> &'static str {
        match self {
            OmniError::Invalid(_) => "invalid_value",
            OmniError::NotFound(_) => "not_found",
            OmniError::Conflict(_) => "conflict",
            OmniError::Forbidden(_) => "forbidden",
            OmniError::Credentials(_) => "credentials_rejected",
            OmniError::Platform(_) => "platform_unavailable",
            OmniError::Vault(_) => "vault_error",
            OmniError::Database(_) | OmniError::Audit(_) | OmniError::Internal(_) => {
                "internal_error"
            }
        }
    }
}
