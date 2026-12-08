//! Revisions and the append-only activity log of Ochna CMS (ADR-009).
//!
//! * [`migrate`]: this crate's own, idempotent migrations (`ochna_activity`,
//!   `ochna_revisions`, the append-only triggers).
//! * [`AuditService::record`]: append an activity (and the revision it
//!   produced) **inside the transaction of the change**, so the log and the
//!   data commit or roll back together.
//! * [`AuditService::list_activity`], [`AuditService::list_revisions`],
//!   [`AuditService::get_revision`]: read it back.
//! * [`versions`]: pending draft versions of published items (ADR-017).
//! * [`Actor`]: who acted, independent of `ochna-auth`'s request types.
//!
//! The crate never decides permissions: callers (the server's routes) do.

mod delta;
mod error;
mod migrate;
mod model;
mod service;
pub mod versions;

pub use delta::{delta, pick};
pub use error::{AuditError, Result};
pub use migrate::{STEPS as MIGRATION_STEPS, Step as MigrationStep, checksum, migrate};
pub use model::{
    Activity, ActivityFilter, ActivityRecord, Actor, ActorKind, DEFAULT_PAGE, MAX_PAGE, Page,
    Recorded, Revision, RevisionRecord, SCHEMA_COLLECTION, actions, valid_action,
};
pub use service::AuditService;
