//! Mapping of adapter errors to GraphQL errors.
//!
//! Every error the adapter raises carries `extensions.code`, the same stable
//! machine-readable code REST puts in `error.code`, plus `extensions.status`
//! (the HTTP status REST answers with for the same failure; GraphQL itself
//! answers `200` for execution errors) and, when REST has them,
//! `extensions.details`.

use async_graphql::{Error, ErrorExtensions, ServerError, Value};

use crate::backend::GqlError;

impl From<GqlError> for Error {
    fn from(e: GqlError) -> Self {
        let GqlError {
            status,
            code,
            message,
            details,
        } = e;
        Error::new(message).extend_with(move |_, ext| {
            ext.set("code", code.clone());
            ext.set("status", i64::from(status));
            if let Some(d) = details
                .as_ref()
                .and_then(|d| Value::from_json(d.clone()).ok())
            {
                ext.set("details", d);
            }
        })
    }
}

/// A request-level error (no resolver involved) with a code.
pub(crate) fn server_error(e: GqlError) -> ServerError {
    Error::from(e).into_server_error(Default::default())
}

/// The code of a GraphQL error, if it has one.
pub fn error_code(e: &ServerError) -> Option<&str> {
    match e.extensions.as_ref()?.get("code")? {
        Value::String(s) => Some(s.as_str()),
        _ => None,
    }
}

/// Make sure every error of a response has a `code`: errors raised by the
/// GraphQL engine itself (syntax, validation, unknown fields, variables of the
/// wrong type) are client mistakes (`invalid_request`, 400); an engine error
/// inside a resolver's path that is not ours means a bug (`internal_error`).
pub(crate) fn ensure_codes(errors: &mut [ServerError]) {
    for e in errors {
        if error_code(e).is_some() {
            continue;
        }
        let (code, status) = if e.path.is_empty() {
            ("invalid_request", 400)
        } else {
            tracing::error!(error = %e.message, "graphql engine error inside a resolver");
            e.message = "internal error".into();
            ("internal_error", 500)
        };
        let ext = e.extensions.get_or_insert_with(Default::default);
        ext.set("code", code);
        ext.set("status", status);
    }
}
