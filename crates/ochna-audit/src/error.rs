//! Errors of the audit crate.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuditError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("audit migration failed: {0}")]
    Migration(String),
    /// A caller passed something the log cannot store (bad action name, ...).
    #[error("invalid audit record: {0}")]
    Invalid(String),
}

pub type Result<T, E = AuditError> = std::result::Result<T, E>;
