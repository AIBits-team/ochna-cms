//! Change sets: agents (and people) never write directly. Every write becomes
//! a change set: a list of operations (schema, item, permission, publish)
//! that is
//!
//! 1. **proposed** and stored ([`ChangeSetService::propose`]),
//! 2. **planned** by a dry run with the author's permissions: planner class,
//!    affected rows, permission verdict and failures per operation
//!    ([`PlanReport`]),
//! 3. **decided** by a pure policy over the plan and the author's autonomy
//!    level ([`decide`]); destructive steps and permission changes always
//!    need a person,
//! 4. **applied** in ONE transaction, checked against the schema version it
//!    was planned on, with the author's (not the approver's) scope, capturing
//!    the before-state as an inverse per operation,
//! 5. **undone** by applying the inverses as a new change set.
//!
//! Item writes go through the enforcement point via the [`ItemGate`] trait
//! (implemented by `ochna-server`); schema operations through
//! `ochna_schema::SchemaService::apply_in`. See ADR-012 and
//! `docs/change-sets.md`.

mod error;
mod exec;
mod gate;
mod migrate;
mod model;
mod op;
mod plan;
mod service;

pub use error::{ChangeSetError, GateError, Result};
pub use exec::MAX_INVERSE_ROWS;
pub use gate::{Event, ItemGate, ItemWrite};
pub use migrate::{STEPS as MIGRATION_STEPS, Step as MigrationStep, checksum, migrate};
pub use model::{Author, AuthorKind, ChangeSet, Proposal, Proposed, Status, StoredOp};
pub use ochna_auth::AutonomyLevel;
pub use op::{ChangeOp, CollectionPatchJson, FieldPatchJson, OpKind, SchemaOp};
pub use plan::{Decision, OpPlan, PermissionVerdict, PlanReport, StepPreview, decide};
pub use service::{
    Abilities, Ability, ChangeSetService, ListFilter, MAX_OPS, MAX_REASON_CHARS, MAX_TITLE_CHARS,
    MAX_UNDO_OPS, abilities, check_approval, is_author, level_of,
};
