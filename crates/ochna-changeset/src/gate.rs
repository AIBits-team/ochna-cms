//! The seam to the single enforcement point (ADR-003).
//!
//! Item writes of a change set must go through the same permission checks as
//! a REST write, with the AUTHOR's scope, inside the change set's
//! transaction. The enforcement point lives in `ochna-server`
//! (`enforce.rs`), which depends on this crate, so it is reached through this
//! trait: `ochna-server` implements it with its `Enforcer`. This crate never
//! builds a permission scope itself.

use std::sync::Arc;

use async_trait::async_trait;
use ochna_auth::{Accountability, Action};
use ochna_query::Record;
use ochna_schema::SchemaSnapshot;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::GateError;

/// One item write.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemWrite {
    Create {
        collection: String,
        data: Record,
    },
    Update {
        collection: String,
        key: Uuid,
        data: Record,
    },
    Delete {
        collection: String,
        key: Uuid,
    },
}

#[async_trait]
pub trait ItemGate: Send + Sync {
    /// Whether `who` may perform `action` on `collection`, writing `fields`
    /// (empty for deletes). `Err(reason)` when not. Used for the plan's
    /// permission verdicts; the write itself is checked again by [`write`].
    ///
    /// [`write`]: ItemGate::write
    fn check(
        &self,
        who: &Accountability,
        collection: &str,
        action: Action,
        fields: &[String],
    ) -> Result<(), String>;

    /// Perform one write as `who` on `conn` (an open transaction, never
    /// committed here), compiled against `snapshot` (which may contain
    /// uncommitted schema changes of the same transaction), with the
    /// enforcement point's post-write checks. Returns the written rows as the
    /// author may read them (`id` is always present).
    async fn write(
        &self,
        conn: &mut PgConnection,
        snapshot: Arc<SchemaSnapshot>,
        who: &Accountability,
        write: ItemWrite,
    ) -> Result<Vec<Record>, GateError>;
}
