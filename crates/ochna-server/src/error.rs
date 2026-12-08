//! HTTP error mapping. Every error body has the shape
//! `{"error": {"code": "...", "message": "...", "details"?: {...}, "sql"?: "..."}}`.
//! Server-side failures never leak their cause: the client sees
//! `internal error`, the log has the details.

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use ochna_auth::AuthError;
use ochna_core::Error;
use ochna_query::QueryError;
use serde_json::{Value, json};
use tracing::error;

#[derive(Debug)]
pub enum ApiError {
    /// Malformed JSON body or query string (400, `invalid_request`).
    BadRequest(String),
    /// Anything raised by the schema layer (Phase 0 shapes).
    Domain(Error),
    /// Raised by the query layer.
    Query(QueryError),
    /// Raised by the auth layer.
    Auth(AuthError),
    /// No (valid) identity but one is needed: 401 `unauthenticated`.
    Unauthenticated,
    /// Any other explicit error.
    Http {
        status: StatusCode,
        code: &'static str,
        message: String,
        details: Option<Value>,
    },
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        ApiError::Domain(e)
    }
}

impl From<QueryError> for ApiError {
    fn from(e: QueryError) -> Self {
        ApiError::Query(e)
    }
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        ApiError::Auth(e)
    }
}

impl ApiError {
    pub fn http(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        ApiError::Http {
            status,
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::http(StatusCode::FORBIDDEN, "forbidden", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::http(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub fn invalid_operation(message: impl Into<String>) -> Self {
        Self::http(StatusCode::BAD_REQUEST, "invalid_operation", message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        let message = message.into();
        error!(error = %message, "internal error");
        Self::http(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "internal error",
        )
    }

    /// `400 invalid_value` naming the offending field.
    pub fn invalid_value(field: &str, message: impl Into<String>) -> Self {
        ApiError::Http {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_value",
            message: message.into(),
            details: Some(json!({ "field": field })),
        }
    }

    pub fn with_details(mut self, d: Value) -> Self {
        if let ApiError::Http { details, .. } = &mut self {
            *details = Some(d);
        }
        self
    }
}

fn domain_status(e: &Error) -> StatusCode {
    match e {
        Error::Validation(_) => StatusCode::UNPROCESSABLE_ENTITY,
        Error::NotFound(_) => StatusCode::NOT_FOUND,
        Error::Conflict(_) | Error::MigrationFailed { .. } => StatusCode::CONFLICT,
        Error::Busy => StatusCode::SERVICE_UNAVAILABLE,
        Error::Config(_) | Error::Database(_) | Error::Internal(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// Status for a query error code (see `docs/api-phase1.md`).
fn query_status(e: &QueryError) -> StatusCode {
    match e {
        QueryError::UnknownCollection(_) => StatusCode::NOT_FOUND,
        QueryError::UnknownField { .. } | QueryError::MissingField(_) => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        QueryError::InvalidFilter(_)
        | QueryError::InvalidOperator(_)
        | QueryError::InvalidValue { .. }
        | QueryError::TooManyConditions { .. }
        | QueryError::FilterTooDeep { .. }
        | QueryError::LimitExceeded(_)
        | QueryError::InvalidOperation(_) => StatusCode::BAD_REQUEST,
        QueryError::UnresolvedVariable(_) | QueryError::FieldNotAllowed { .. } => {
            StatusCode::FORBIDDEN
        }
        QueryError::NotSupported(_) => StatusCode::NOT_IMPLEMENTED,
        QueryError::Conflict { .. } => StatusCode::CONFLICT,
        QueryError::Database(_) | QueryError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn respond(status: StatusCode, code: &str, message: &str, details: Option<Value>) -> Response {
    let mut err = json!({ "code": code, "message": message });
    if let Some(d) = details {
        err["details"] = d;
    }
    (status, Json(json!({ "error": err }))).into_response()
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            ApiError::BadRequest(msg) => {
                respond(StatusCode::BAD_REQUEST, "invalid_request", &msg, None)
            }
            ApiError::Unauthenticated => respond(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "authentication required",
                None,
            ),
            ApiError::Http {
                status,
                code,
                message,
                details,
            } => respond(status, code, &message, details),
            ApiError::Domain(e) => domain_response(e),
            ApiError::Query(e) => query_response(e),
            ApiError::Auth(e) => auth_response(e),
        }
    }
}

/// `503 database_unavailable` with `Retry-After`: the database cannot be
/// reached right now (a lost connection, a pool that timed out, a server that
/// is restarting). Clients and load balancers can tell it from a bug (500).
fn unavailable_response(cause: &sqlx::Error) -> Response {
    error!(error = %cause, "database unavailable");
    let mut resp = respond(
        StatusCode::SERVICE_UNAVAILABLE,
        "database_unavailable",
        "the database is unavailable, retry shortly",
        None,
    );
    resp.headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static("1"));
    resp
}

fn domain_response(e: Error) -> Response {
    if let Error::Database(inner) = &e
        && ochna_db::is_unavailable(inner)
    {
        return unavailable_response(inner);
    }
    let status = domain_status(&e);
    // Do not leak driver internals for unexpected failures.
    let message = match &e {
        Error::Database(inner) => {
            error!(error = %inner, "database error");
            "internal error".to_string()
        }
        Error::Internal(m) | Error::Config(m) => {
            error!(error = %m, "internal error");
            "internal error".to_string()
        }
        other => other.to_string(),
    };
    let mut err = json!({ "code": e.code(), "message": message });
    if let Error::MigrationFailed { sql: Some(sql), .. } = &e {
        err["sql"] = json!(sql);
    }
    let mut resp = (status, Json(json!({ "error": err }))).into_response();
    if matches!(e, Error::Busy) {
        resp.headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static("1"));
    }
    resp
}

fn query_response(e: QueryError) -> Response {
    if let QueryError::Database(inner) = &e
        && ochna_db::is_unavailable(inner)
    {
        return unavailable_response(inner);
    }
    let status = query_status(&e);
    match &e {
        QueryError::Database(inner) => {
            error!(error = %inner, "database error");
            return respond(status, "internal_error", "internal error", None);
        }
        QueryError::Internal(m) => {
            error!(error = %m, "internal error");
            return respond(status, "internal_error", "internal error", None);
        }
        // The database message would quote the clashing key value, which may
        // belong to a row the caller cannot see.
        QueryError::Conflict { constraint, .. } => {
            return respond(
                status,
                "conflict",
                "a unique constraint was violated",
                constraint.as_ref().map(|c| json!({ "constraint": c })),
            );
        }
        QueryError::InvalidValue { field, .. } | QueryError::FieldNotAllowed { field, .. } => {
            return respond(
                status,
                e.code(),
                &e.to_string(),
                Some(json!({ "field": field })),
            );
        }
        _ => {}
    }
    respond(status, e.code(), &e.to_string(), None)
}

fn auth_response(e: AuthError) -> Response {
    if let AuthError::Database(inner) = &e
        && ochna_db::is_unavailable(inner)
    {
        return unavailable_response(inner);
    }
    let status = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    match &e {
        AuthError::Database(_)
        | AuthError::Internal(_)
        | AuthError::Config(_)
        | AuthError::Migration(_) => {
            error!(error = ?e, "auth internal error");
            respond(status, "internal_error", "internal error", None)
        }
        AuthError::TooManyAttempts { retry_after } => {
            let secs = retry_after.as_secs().max(1);
            let mut resp = respond(
                status,
                e.code(),
                &e.to_string(),
                Some(json!({ "retry_after": secs })),
            );
            if let Ok(v) = HeaderValue::from_str(&secs.to_string()) {
                resp.headers_mut().insert(RETRY_AFTER, v);
            }
            resp
        }
        _ => respond(status, e.code(), &e.to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn query_codes_map_to_expected_statuses() {
        let cases: Vec<(QueryError, StatusCode, &str)> = vec![
            (
                QueryError::UnknownCollection("x".into()),
                StatusCode::NOT_FOUND,
                "unknown_collection",
            ),
            (
                QueryError::InvalidFilter("x".into()),
                StatusCode::BAD_REQUEST,
                "invalid_filter",
            ),
            (
                QueryError::FieldNotAllowed {
                    field: "f".into(),
                    reason: "r".into(),
                },
                StatusCode::FORBIDDEN,
                "field_not_allowed",
            ),
            (
                QueryError::MissingField("f".into()),
                StatusCode::UNPROCESSABLE_ENTITY,
                "missing_field",
            ),
            (
                QueryError::Conflict {
                    constraint: None,
                    message: "dup key (x)=(secret)".into(),
                },
                StatusCode::CONFLICT,
                "conflict",
            ),
            (
                QueryError::Internal("boom".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
            ),
        ];
        for (e, status, code) in cases {
            let resp = ApiError::Query(e).into_response();
            assert_eq!(resp.status(), status, "{code}");
            let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
                .await
                .unwrap();
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["error"]["code"], code);
            let msg = v["error"]["message"].as_str().unwrap();
            assert!(!msg.contains("secret") && !msg.contains("boom"), "{msg}");
        }
    }

    #[tokio::test]
    async fn an_unreachable_database_is_503_with_retry_after_not_500() {
        let io = || sqlx::Error::Io(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let cases = vec![
            ApiError::Domain(Error::Database(sqlx::Error::PoolTimedOut)),
            ApiError::Query(QueryError::Database(io())),
            ApiError::Auth(AuthError::Database(sqlx::Error::PoolClosed)),
        ];
        for e in cases {
            let resp = e.into_response();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(resp.headers()[RETRY_AFTER], "1");
            let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
                .await
                .unwrap();
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["error"]["code"], "database_unavailable");
        }
        // a bad statement is still a bug (500), not "unavailable"
        let resp = ApiError::Domain(Error::Database(sqlx::Error::RowNotFound)).into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn auth_codes_map_and_throttle_sets_retry_after() {
        let resp = ApiError::Auth(AuthError::TooManyAttempts {
            retry_after: std::time::Duration::from_secs(7),
        })
        .into_response();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(resp.headers()[RETRY_AFTER], "7");
        let resp = ApiError::Auth(AuthError::TokenExpired).into_response();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let resp = ApiError::Auth(AuthError::Database(sqlx::Error::RowNotFound)).into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"]["message"], "internal error");
    }
}
