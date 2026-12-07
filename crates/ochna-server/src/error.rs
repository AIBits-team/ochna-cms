//! HTTP error mapping. Every error body has the shape
//! `{"error": {"code": "...", "message": "...", "sql"?: "..."}}`.

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use ochna_core::Error;
use serde_json::json;
use tracing::error;

pub enum ApiError {
    /// Malformed JSON body or query string (400, `invalid_request`).
    BadRequest(String),
    /// Anything raised by the domain layer.
    Domain(Error),
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        ApiError::Domain(e)
    }
}

fn status_of(e: &Error) -> StatusCode {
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

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let e = match self {
            ApiError::BadRequest(msg) => {
                let body = json!({ "error": { "code": "invalid_request", "message": msg } });
                return (StatusCode::BAD_REQUEST, Json(body)).into_response();
            }
            ApiError::Domain(e) => e,
        };
        let status = status_of(&e);
        // Do not leak driver internals for unexpected failures.
        let message = match &e {
            Error::Database(inner) => {
                error!(error = %inner, "database error");
                "internal database error".to_string()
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
}
