//! Runtime schema management: field types, collection definitions, the
//! immutable snapshot, the migration planner, the DDL compiler, the
//! transactional apply service and cross-node sync.

pub mod annotation;
pub mod ddl;
pub mod field;
pub mod ident;
pub mod model;
pub mod planner;
pub mod service;
pub mod store;
pub mod sync;
pub mod workflow;

pub use field::{FieldDef, FieldType};
pub use model::{
    CollectionDef, CollectionMode, DEFAULT_FLEX_MAX_ATTRIBUTES, FLEX_MAX_ATTRIBUTES_LIMIT,
    FlexSettings, SchemaHandle, SchemaSnapshot, WorkflowMode,
};
pub use planner::{CompiledOp, OpClass, Operation, Plan, PlannedOp};
pub use service::{
    ApplyHook, ApplyOptions, Change, ChangeReport, CollectionPatch, FieldPatch, FlexHook,
    HookFuture, NoHook, SchemaService,
};
