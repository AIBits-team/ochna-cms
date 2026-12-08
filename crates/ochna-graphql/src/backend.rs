//! The seam between this crate and the server: everything the GraphQL
//! adapter needs from the single enforcement point (ADR-003).
//!
//! `ochna-server` implements [`Backend`] on top of its `Enforcer`, so a
//! GraphQL operation goes through exactly the same permission resolution,
//! scope building, post-write checks and SQL compilation as a REST request.
//! This crate never talks to `ochna-query`'s executor or to the database
//! itself, and it contains no authorisation logic.

use std::sync::Arc;

use ochna_auth::{Accountability, Action};
use ochna_query::{Filter, ItemVersion, Output, Record, SortSpec, Target, WorkflowOp};
use ochna_schema::SchemaSnapshot;
use serde_json::{Value, json};

/// An error as the REST adapter would report it, reduced to what any protocol
/// needs: an HTTP-equivalent status, the stable machine-readable `code`, a
/// message and optional structured details.
#[derive(Debug, Clone, PartialEq)]
pub struct GqlError {
    /// The status REST answers with for the same failure (informational in
    /// GraphQL, where the transport status is `200` for execution errors).
    pub status: u16,
    /// Stable machine-readable code (`field_not_allowed`, `forbidden`, ...).
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl GqlError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        GqlError {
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

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(400, "invalid_request", message)
    }

    pub fn invalid_operation(message: impl Into<String>) -> Self {
        Self::new(400, "invalid_operation", message)
    }

    pub fn invalid_value(field: &str, message: impl Into<String>) -> Self {
        Self::new(400, "invalid_value", message).with_details(json!({ "field": field }))
    }

    pub fn limit_exceeded(message: impl Into<String>) -> Self {
        Self::new(400, "limit_exceeded", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, "not_found", message)
    }

    pub fn internal(message: impl AsRef<str>) -> Self {
        tracing::error!(error = message.as_ref(), "graphql internal error");
        Self::new(500, "internal_error", "internal error")
    }
}

// No `Display` / `std::error::Error`: that would make `?` convert a `GqlError` through
// async-graphql's blanket `From<impl Display>` and silently drop `extensions.code`.

/// Parameters of a list request, already parsed (same shape as the REST
/// adapter's).
#[derive(Debug, Default, Clone)]
pub struct ReadParams {
    /// `None` = every readable field.
    pub fields: Option<Vec<String>>,
    pub filter: Option<Filter>,
    pub sort: Vec<SortSpec>,
    pub limit: Option<u32>,
    pub offset: u64,
    pub total_count: bool,
    /// `Draft` shows pending draft versions (ADR-017).
    pub version: ItemVersion,
}

/// The operations the adapter performs, all of them through the enforcement
/// point. Implemented by `ochna-server`.
#[async_trait::async_trait]
pub trait Backend: Send + Sync + 'static {
    /// The node's current schema snapshot. The GraphQL schema is generated
    /// from it and rebuilt when its `version` changes.
    fn snapshot(&self) -> Arc<SchemaSnapshot>;

    async fn read(
        &self,
        who: &Accountability,
        collection: &str,
        params: ReadParams,
    ) -> Result<Output, GqlError>;

    async fn create(
        &self,
        who: &Accountability,
        collection: &str,
        items: Vec<Record>,
    ) -> Result<Vec<Record>, GqlError>;

    async fn update(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        patch: Record,
    ) -> Result<Vec<Record>, GqlError>;

    async fn delete(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
    ) -> Result<Vec<Record>, GqlError>;

    /// [`update`](Backend::update) for one item that also checks
    /// `expected_draft_version` against its pending draft version (ADR-017).
    async fn update_with(
        &self,
        who: &Accountability,
        collection: &str,
        target: Target,
        patch: Record,
        expected_draft_version: Option<i64>,
    ) -> Result<Vec<Record>, GqlError> {
        if expected_draft_version.is_some() {
            return Err(GqlError::new(
                501,
                "not_supported",
                "this backend has no draft versions",
            ));
        }
        self.update(who, collection, target, patch).await
    }

    /// What is pending on one item (ADR-017).
    async fn draft_info(
        &self,
        who: &Accountability,
        collection: &str,
        _id: uuid::Uuid,
    ) -> Result<Record, GqlError> {
        let _ = (who, collection);
        Err(GqlError::new(
            501,
            "not_supported",
            "this backend has no draft versions",
        ))
    }

    /// Discard the pending draft version of one item (ADR-017); returns the
    /// published item.
    async fn discard_draft(
        &self,
        who: &Accountability,
        collection: &str,
        _id: uuid::Uuid,
        _expected_draft_version: Option<i64>,
    ) -> Result<Record, GqlError> {
        let _ = (who, collection);
        Err(GqlError::new(
            501,
            "not_supported",
            "this backend has no draft versions",
        ))
    }

    /// Publish, unpublish or schedule items (the `publish` permission;
    /// ADR-013). Returns the items that changed; for one item that is already
    /// in the requested state, the item itself.
    async fn workflow(
        &self,
        who: &Accountability,
        collection: &str,
        _target: Target,
        _op: WorkflowOp,
    ) -> Result<Vec<Record>, GqlError> {
        let _ = (who, collection);
        Err(GqlError::new(
            501,
            "not_supported",
            "this backend has no content workflow",
        ))
    }

    /// May the caller attempt `action` on `collection` at all? Used by
    /// requests that turn out to be no-ops (an empty id list).
    async fn authorize(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
    ) -> Result<(), GqlError>;
}

/// Errors the adapter itself meets before it calls the backend (a filter that
/// does not parse). Same codes, statuses and messages as the REST adapter
/// gives the same `QueryError`; the server's tests compare the two.
impl From<ochna_query::QueryError> for GqlError {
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
            Q::Database(_) | Q::Internal(_) => return GqlError::internal(e.to_string()),
        };
        let mut out = GqlError::new(status, e.code(), e.to_string());
        if let Q::InvalidValue { field, .. } | Q::FieldNotAllowed { field, .. } = &e {
            out = out.with_details(json!({ "field": field }));
        }
        out
    }
}
