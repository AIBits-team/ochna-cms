//! Errors of the query layer. Every variant has a stable machine-readable
//! [`code`](QueryError::code); adapters map codes to protocol-level statuses.

use ochna_core::Error as CoreError;

pub type Result<T, E = QueryError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("unknown collection '{0}'")]
    UnknownCollection(String),

    #[error("unknown field '{field}' in collection '{collection}'")]
    UnknownField { collection: String, field: String },

    /// The filter is structurally malformed (not an object, bad `_and` operand, ...).
    #[error("invalid filter: {0}")]
    InvalidFilter(String),

    /// Unknown operator, or operator not applicable to the field's type.
    #[error("invalid operator: {0}")]
    InvalidOperator(String),

    /// A value cannot be converted to the field's type (or violates its limits).
    #[error("invalid value for field '{field}': {message}")]
    InvalidValue { field: String, message: String },

    /// A required (NOT NULL, no default) field is missing from a create.
    #[error("field '{0}' is required")]
    MissingField(String),

    #[error("too many conditions in filter (max {max})")]
    TooManyConditions { max: usize },

    #[error("filter is nested too deeply (max depth {max})")]
    FilterTooDeep { max: usize },

    /// A `$CURRENT_USER`, `$CURRENT_ROLE` or `$NOW` variable has no value.
    #[error("variable {0} cannot be resolved in this context")]
    UnresolvedVariable(String),

    /// The caller's [`Scope`](crate::Scope) does not allow touching the field.
    #[error("field '{field}' is not allowed ({reason})")]
    FieldNotAllowed { field: String, reason: String },

    /// `limit`, number of items or number of ids is out of bounds.
    #[error("{0}")]
    LimitExceeded(String),

    /// The operation is well-formed JSON but makes no sense (empty patch,
    /// no items, empty filter target, ...).
    #[error("invalid operation: {0}")]
    InvalidOperation(String),

    /// A feature that is reserved in the IR but not implemented yet
    /// (for example nested relation selection).
    #[error("not supported: {0}")]
    NotSupported(String),

    /// A unique (or other) constraint rejected the write.
    #[error("conflict: {message}")]
    Conflict {
        constraint: Option<String>,
        message: String,
    },

    #[error("database error: {0}")]
    Database(sqlx::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl QueryError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            QueryError::UnknownCollection(_) => "unknown_collection",
            QueryError::UnknownField { .. } => "unknown_field",
            QueryError::InvalidFilter(_) => "invalid_filter",
            QueryError::InvalidOperator(_) => "invalid_operator",
            QueryError::InvalidValue { .. } => "invalid_value",
            QueryError::MissingField(_) => "missing_field",
            QueryError::TooManyConditions { .. } => "too_many_conditions",
            QueryError::FilterTooDeep { .. } => "filter_too_deep",
            QueryError::UnresolvedVariable(_) => "unresolved_variable",
            QueryError::FieldNotAllowed { .. } => "field_not_allowed",
            QueryError::LimitExceeded(_) => "limit_exceeded",
            QueryError::InvalidOperation(_) => "invalid_operation",
            QueryError::NotSupported(_) => "not_supported",
            QueryError::Conflict { .. } => "conflict",
            QueryError::Database(_) => "database_error",
            QueryError::Internal(_) => "internal_error",
        }
    }

    /// True for errors caused by the request (as opposed to the server).
    pub fn is_client_error(&self) -> bool {
        !matches!(self, QueryError::Database(_) | QueryError::Internal(_))
    }

    pub(crate) fn invalid_value(field: &str, message: impl Into<String>) -> Self {
        QueryError::InvalidValue {
            field: field.to_string(),
            message: message.into(),
        }
    }

    pub(crate) fn not_allowed(field: &str, reason: impl Into<String>) -> Self {
        QueryError::FieldNotAllowed {
            field: field.to_string(),
            reason: reason.into(),
        }
    }
}

impl From<sqlx::Error> for QueryError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &err {
            let message = db.message().to_string();
            match db.code().as_deref() {
                // unique_violation, exclusion_violation
                Some("23505" | "23P01") => {
                    return QueryError::Conflict {
                        constraint: db.constraint().map(str::to_string),
                        message,
                    };
                }
                // not_null_violation, check_violation: the value was refused by the schema.
                Some("23502" | "23514") => {
                    return QueryError::InvalidValue {
                        field: column_of(db.as_ref()),
                        message,
                    };
                }
                // data exceptions: value too long, numeric out of range, bad text representation
                Some(c) if c.starts_with("22") => {
                    return QueryError::InvalidValue {
                        field: column_of(db.as_ref()),
                        message,
                    };
                }
                _ => {}
            }
        }
        QueryError::Database(err)
    }
}

impl From<QueryError> for CoreError {
    fn from(e: QueryError) -> Self {
        match e {
            QueryError::UnknownCollection(_) | QueryError::UnknownField { .. } => {
                CoreError::NotFound(e.to_string())
            }
            QueryError::Conflict { message, .. } => CoreError::Conflict(message),
            QueryError::Database(err) => CoreError::Database(err),
            QueryError::Internal(m) => CoreError::Internal(m),
            other => CoreError::Validation(other.to_string()),
        }
    }
}

fn column_of(db: &dyn sqlx::error::DatabaseError) -> String {
    db.try_downcast_ref::<sqlx::postgres::PgDatabaseError>()
        .and_then(|e| e.column())
        .unwrap_or("?")
        .to_string()
}
