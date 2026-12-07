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
    let mut e = Error::from(e).into_server_error(Default::default());
    // No source position: the error is about the request, not a token of it.
    e.locations.clear();
    e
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

// ---------------------------------------------------------------------------
// Field errors with a path, and null for the failed field
// ---------------------------------------------------------------------------

use std::sync::{Arc, Mutex};

use async_graphql::{
    PathSegment, QueryPathSegment, Response,
    extensions::{
        Extension, ExtensionContext, ExtensionFactory, NextExecute, NextResolve, ResolveInfo,
    },
};

/// The dynamic engine reports a failed field by leaving it out of `data` and
/// without a `path`. GraphQL clients expect `null` plus an error that names
/// the field (`path`), and a partial result: this extension gives them that
/// for every nullable field (the generated schema makes the root fields, the
/// relation fields and all user fields nullable for this reason).
pub(crate) struct FieldErrors;

impl ExtensionFactory for FieldErrors {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(FieldErrorsExt::default())
    }
}

#[derive(Default)]
struct FieldErrorsExt {
    collected: Mutex<Vec<ServerError>>,
}

#[async_graphql::async_trait::async_trait]
impl Extension for FieldErrorsExt {
    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> async_graphql::ServerResult<Option<Value>> {
        let mut path = vec![segment(info.path_node.segment)];
        path.extend(info.path_node.parents().map(|p| segment(p.segment)));
        path.reverse();
        let nullable = !info.return_type.ends_with('!');
        match next.run(ctx, info).await {
            Err(mut e) => {
                if e.path.is_empty() {
                    e.path = path;
                }
                if nullable {
                    self.collected
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(e);
                    Ok(Some(Value::Null))
                } else {
                    Err(e)
                }
            }
            ok => ok,
        }
    }

    async fn execute(
        &self,
        ctx: &ExtensionContext<'_>,
        operation_name: Option<&str>,
        next: NextExecute<'_>,
    ) -> Response {
        let mut response = next.run(ctx, operation_name).await;
        let mut collected = self.collected.lock().unwrap_or_else(|p| p.into_inner());
        response.errors.append(&mut collected);
        response
    }
}

fn segment(s: QueryPathSegment<'_>) -> PathSegment {
    match s {
        QueryPathSegment::Index(i) => PathSegment::Index(i),
        QueryPathSegment::Name(n) => PathSegment::Field(n.to_string()),
    }
}
