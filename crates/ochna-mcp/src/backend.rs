//! The seam between this crate and the server: everything the MCP adapter
//! needs from the single enforcement point (ADR-003).
//!
//! `ochna-server` implements [`Backend`] on top of its `Enforcer`, so an MCP
//! tool call goes through exactly the same permission resolution, scope
//! building and SQL compilation as a REST request. This crate never talks to
//! `ochna-query`'s executor or to the database, and contains no authorisation
//! logic: it only asks the backend.

use std::sync::Arc;

use ochna_auth::Accountability;
use ochna_query::{Filter, Output, SortSpec};
use ochna_schema::SchemaSnapshot;
use serde_json::{Value, json};

/// An error as the REST adapter would report it: HTTP-equivalent status,
/// stable machine-readable `code`, message and optional details. Tool results
/// carry it verbatim so an agent sees the same error a REST client would.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl ToolError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        ToolError {
            status,
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// The tool arguments do not have the documented shape.
    pub fn invalid_arguments(message: impl Into<String>) -> Self {
        Self::new(400, "invalid_arguments", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, "not_found", message)
    }

    pub fn internal(message: impl AsRef<str>) -> Self {
        tracing::error!(error = message.as_ref(), "mcp internal error");
        Self::new(500, "internal_error", "internal error")
    }

    /// The JSON form placed in a tool result (`{"error": {...}}`).
    pub fn to_json(&self) -> Value {
        let mut e = json!({
            "code": self.code,
            "message": self.message,
            "status": self.status,
        });
        if let Some(d) = &self.details {
            e["details"] = d.clone();
        }
        json!({ "error": e })
    }
}

/// Parameters of a read, already parsed (same shape as the REST adapter's).
#[derive(Debug, Default, Clone)]
pub struct ReadParams {
    /// `None` = every readable field.
    pub fields: Option<Vec<String>>,
    pub filter: Option<Filter>,
    pub sort: Vec<SortSpec>,
    pub limit: Option<u32>,
    pub offset: u64,
    pub total_count: bool,
}

/// What the adapter asks of the enforcement point. Implemented by
/// `ochna-server`.
#[async_trait::async_trait]
pub trait Backend: Send + Sync + 'static {
    /// The node's current schema snapshot.
    fn snapshot(&self) -> Arc<SchemaSnapshot>;

    /// The fields the caller may read in `collection` (`None` = all), or the
    /// error a read of the collection would fail with (`forbidden`,
    /// `unauthenticated`). Used to describe only what the caller can see.
    async fn readable_fields(
        &self,
        who: &Accountability,
        collection: &str,
    ) -> Result<Option<Vec<String>>, ToolError>;

    /// A read through the enforcement point.
    async fn read(
        &self,
        who: &Accountability,
        collection: &str,
        params: ReadParams,
    ) -> Result<Output, ToolError>;
}

/// Errors the adapter meets before calling the backend (a filter that does
/// not parse): same codes and statuses as the REST adapter gives them.
impl From<ochna_query::QueryError> for ToolError {
    fn from(e: ochna_query::QueryError) -> Self {
        use ochna_query::QueryError as Q;
        let status = match &e {
            Q::UnknownCollection(_) => 404,
            Q::UnknownField { .. } | Q::MissingField(_) => 422,
            Q::InvalidFilter(_)
            | Q::InvalidOperator(_)
            | Q::InvalidValue { .. }
            | Q::TooManyConditions { .. }
            | Q::FilterTooDeep { .. }
            | Q::LimitExceeded(_)
            | Q::InvalidOperation(_) => 400,
            Q::UnresolvedVariable(_) | Q::FieldNotAllowed { .. } => 403,
            Q::NotSupported(_) => 501,
            Q::Conflict { .. } => 409,
            Q::Database(_) | Q::Internal(_) => return ToolError::internal(e.to_string()),
        };
        let mut out = ToolError::new(status, e.code(), e.to_string());
        if let Q::InvalidValue { field, .. } | Q::FieldNotAllowed { field, .. } = &e {
            out = out.with_details(json!({ "field": field }));
        }
        out
    }
}
