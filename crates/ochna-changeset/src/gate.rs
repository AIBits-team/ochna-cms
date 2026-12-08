//! The seam to the single enforcement point (ADR-003).
//!
//! Item writes of a change set must go through the same permission checks as
//! a REST write, with the AUTHOR's scope, inside the change set's
//! transaction. The enforcement point lives in `ochna-server`
//! (`enforce.rs`), which depends on this crate, so it is reached through this
//! trait: `ochna-server` implements it with its `Enforcer`. This crate never
//! builds a permission scope itself.
//!
//! The same trait is the seam to the activity log (ADR-009): item writes are
//! recorded by the enforcement point with the change set's id, and
//! [`ItemGate::schema_applied`] / [`ItemGate::event`] record schema changes
//! and the change set's own lifecycle on the change set's transaction. Both
//! default to doing nothing, so a gate without a log still works.

use std::sync::Arc;

use async_trait::async_trait;
use ochna_auth::{Accountability, Action};
use ochna_query::Record;
use ochna_schema::{Change, ChangeReport, SchemaSnapshot};
use serde_json::Value;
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
    /// Publish, or unpublish back to `draft`, one item of a collection with a
    /// content workflow (the `publish` permission; ADR-013). Returns no rows
    /// when the item was already in that state.
    Publish {
        collection: String,
        key: Uuid,
        unpublish: bool,
    },
}

/// A step in a change set's life, recorded in the activity log as
/// `change_set.<verb>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Event {
    /// Stored and planned (also for undo sets; the summary has `undo_of`).
    Propose,
    /// A person approved it (recorded right before `Apply`).
    Approve,
    /// A person (or the author) rejected it.
    Reject,
    /// It was applied (by approval or auto-apply).
    Apply,
    /// Someone asked to undo it; the summary names the undo set.
    Undo,
}

impl Event {
    /// The activity action (`change_set.propose`, ...).
    pub fn action(self) -> &'static str {
        match self {
            Event::Propose => "change_set.propose",
            Event::Approve => "change_set.approve",
            Event::Reject => "change_set.reject",
            Event::Apply => "change_set.apply",
            Event::Undo => "change_set.undo",
        }
    }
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
    /// author may read them (`id` is always present). `change_set` is the set
    /// being applied (`None` in a dry run), for the activity log.
    async fn write(
        &self,
        conn: &mut PgConnection,
        snapshot: Arc<SchemaSnapshot>,
        who: &Accountability,
        write: ItemWrite,
        change_set: Option<Uuid>,
    ) -> Result<Vec<Record>, GateError>;

    /// A schema operation of change set `change_set` was applied on `conn`
    /// (not called in dry runs). `who` is the author.
    async fn schema_applied(
        &self,
        _conn: &mut PgConnection,
        _who: &Accountability,
        _change_set: Uuid,
        _change: &Change,
        _report: &ChangeReport,
    ) -> Result<(), GateError> {
        Ok(())
    }

    /// Record a lifecycle step of `change_set` on `conn` (the transaction
    /// that makes the step happen). `who` is the actor.
    async fn event(
        &self,
        _conn: &mut PgConnection,
        _who: &Accountability,
        _change_set: Uuid,
        _event: Event,
        _summary: Value,
    ) -> Result<(), GateError> {
        Ok(())
    }
}
