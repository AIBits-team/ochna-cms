//! Operation IR, filter language and SQL compiler/executor (ADR-003).
//!
//! * [`ir`]: the protocol-independent operations (`Read`, `Create`, `Update`,
//!   `Delete`), the permission [`Scope`] and the [`Output`].
//! * [`filter`]: the JSON filter language as a typed AST, with dynamic
//!   variables (`$CURRENT_USER`, `$CURRENT_ROLE`, `$NOW`).
//! * [`compile()`]: validate against a `SchemaSnapshot`, apply the scope and
//!   produce parameterised SQL.
//! * [`execute`]: compile and run against a `PgPool`.
//!
//! Permissions are *not* decided here: the enforcement point builds a
//! [`Scope`] and this crate applies it.

pub mod coerce;
pub mod compile;
pub mod error;
pub mod exec;
pub mod filter;
pub mod ir;

pub use coerce::Bind;
pub use compile::{Compiled, CountQuery, OpKind, check_operator_for, compile};
pub use error::{QueryError, Result};
pub use exec::{bind_all, execute, execute_in, run, run_in};
pub use filter::{
    Condition, Filter, MAX_FILTER_CONDITIONS, MAX_FILTER_DEPTH, MAX_IN_VALUES, Op, VarContext,
};
pub use ir::{
    CreateOp, DEFAULT_LIMIT, DeleteOp, FieldSelector, ItemVersion, MAX_BATCH, MAX_LIMIT, Operation,
    Output, ReadOp, Record, Scope, SortSpec, Target, UpdateOp, WorkflowOp,
};
