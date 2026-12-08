//! Errors of the change set service. Transport-agnostic: `ochna-server` maps
//! them onto HTTP statuses.

use crate::plan::PlanReport;

pub type Result<T, E = ChangeSetError> = std::result::Result<T, E>;

/// Why an item write was refused or failed, as the enforcement point reported
/// it (HTTP status, machine code and message of the REST error envelope).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GateError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for GateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ChangeSetError {
    /// The request itself is malformed (no operations, bad op JSON, ...).
    #[error("{0}")]
    Validation(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Forbidden(String),

    /// The caller may approve change sets in general but not this one:
    /// `approval_level_too_low` (the set's risk class is above the role's
    /// ability) or `separation_of_duties` (they proposed it themselves, or
    /// their agent did). ADR-015.
    #[error("{message}")]
    ApprovalDenied { code: &'static str, message: String },

    /// The change set is not in a state that allows this transition.
    #[error("{0}")]
    InvalidState(String),

    /// The schema moved since the set was planned and the plan changed: the
    /// set is back to `proposed` with the new plan, nothing was applied.
    #[error("{message}")]
    Conflict {
        message: String,
        plan: Box<PlanReport>,
    },

    /// Applying failed; the transaction was rolled back and the set is
    /// `failed`. `seq` is the operation that failed, if known.
    #[error("operation {seq:?} failed: {code}: {message}")]
    ApplyFailed {
        seq: Option<usize>,
        code: String,
        message: String,
    },

    /// An operation kind that cannot be applied yet (permission, publish).
    #[error("{0}")]
    NotSupported(String),

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl ChangeSetError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            ChangeSetError::Validation(_) => "validation_error",
            ChangeSetError::NotFound(_) => "not_found",
            ChangeSetError::Forbidden(_) => "forbidden",
            ChangeSetError::ApprovalDenied { code, .. } => code,
            ChangeSetError::InvalidState(_) => "invalid_state",
            ChangeSetError::Conflict { .. } => "change_set_conflict",
            ChangeSetError::ApplyFailed { .. } => "apply_failed",
            ChangeSetError::NotSupported(_) => "not_supported",
            ChangeSetError::Database(_) => "database_error",
            ChangeSetError::Internal(_) => "internal_error",
        }
    }
}

impl From<serde_json::Error> for ChangeSetError {
    fn from(e: serde_json::Error) -> Self {
        ChangeSetError::Internal(format!("json: {e}"))
    }
}

impl From<ochna_core::Error> for ChangeSetError {
    fn from(e: ochna_core::Error) -> Self {
        match e {
            ochna_core::Error::Database(d) => ChangeSetError::Database(d),
            other => ChangeSetError::Internal(other.to_string()),
        }
    }
}

impl From<ochna_auth::AuthError> for ChangeSetError {
    fn from(e: ochna_auth::AuthError) -> Self {
        match e {
            ochna_auth::AuthError::Database(d) => ChangeSetError::Database(d),
            ochna_auth::AuthError::NotFound(what) => {
                ChangeSetError::NotFound(format!("{what} not found"))
            }
            other => ChangeSetError::Internal(other.to_string()),
        }
    }
}
