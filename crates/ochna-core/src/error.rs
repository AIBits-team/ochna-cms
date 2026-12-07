//! The error type shared by every crate in the workspace.
//!
//! It is deliberately transport-agnostic: the HTTP layer maps it onto status
//! codes in `ochna-server`.

/// Result alias used across the workspace.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The caller sent something invalid (bad identifier, unknown type, ...).
    #[error("{0}")]
    Validation(String),

    /// A referenced collection or field does not exist.
    #[error("{0}")]
    NotFound(String),

    /// The request is valid but clashes with current state (duplicate name,
    /// unique violation, ...).
    #[error("{0}")]
    Conflict(String),

    /// Another schema change currently holds the DDL lock and it did not become
    /// available within `lock_timeout`. Safe to retry.
    #[error("another schema change is in progress; retry shortly")]
    Busy,

    /// A DDL statement of the migration plan failed. The whole transaction
    /// (DDL and registry rows) was rolled back.
    #[error("migration failed and was rolled back: {message}")]
    MigrationFailed {
        message: String,
        sql: Option<String>,
    },

    #[error("configuration error: {0}")]
    Config(String),

    #[error("database error: {0}")]
    Database(sqlx::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl Error {
    /// Stable machine-readable code, part of the HTTP contract.
    pub fn code(&self) -> &'static str {
        match self {
            Error::Validation(_) => "validation_error",
            Error::NotFound(_) => "not_found",
            Error::Conflict(_) => "conflict",
            Error::Busy => "schema_busy",
            Error::MigrationFailed { .. } => "migration_failed",
            Error::Config(_) => "configuration_error",
            Error::Database(_) => "database_error",
            Error::Internal(_) => "internal_error",
        }
    }

    pub fn validation(msg: impl Into<String>) -> Self {
        Error::Validation(msg.into())
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Error::NotFound(msg.into())
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Error::Conflict(msg.into())
    }
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &err {
            match db.code().as_deref() {
                // lock_not_available: raised when `lock_timeout` expires.
                Some("55P03") => return Error::Busy,
                // unique_violation, duplicate_table, duplicate_column, duplicate_object
                Some("23505" | "42P07" | "42701" | "42710") => {
                    return Error::Conflict(db.message().to_string());
                }
                _ => {}
            }
        }
        Error::Database(err)
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Error::Internal(format!("json: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_stable() {
        assert_eq!(Error::Busy.code(), "schema_busy");
        assert_eq!(Error::validation("x").code(), "validation_error");
    }
}
