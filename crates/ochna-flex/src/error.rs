//! Errors. The data-path functions return [`ochna_query::QueryError`] so that
//! adapters can map flex and typed collections with the same code; registry
//! management and connection failures use it too (`InvalidOperation`,
//! `Conflict`, `UnknownCollection`, ...).

pub use ochna_query::{QueryError, Result};
