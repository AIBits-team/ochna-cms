//! The GraphQL protocol adapter of Ochna (ADR-003, ADR-006).
//!
//! A thin adapter over the same Operation IR and the same enforcement point as
//! REST: it generates a GraphQL schema from the live `SchemaSnapshot`,
//! translates GraphQL operations to IR calls through the [`Backend`] trait
//! (implemented by `ochna-server` on top of its `Enforcer`), and translates
//! rows and errors back. It performs no authorisation of its own.
//!
//! * [`GraphqlService`]: schema cache per version + request execution.
//! * [`Backend`]: the seam to the enforcement point.
//! * [`GraphqlOptions`]: depth / complexity limits, introspection, playground.
//! * [`parity`]: run the same logical operation through REST and GraphQL and
//!   compare (used by tests and by the cross-protocol conformance suite).

pub mod backend;
pub mod error;
mod input;
pub mod limits;
mod loader;
pub mod names;
pub mod options;
pub mod parity;
pub mod relations;
mod schema;
mod service;

pub use backend::{Backend, GqlError, ReadParams};
pub use options::{GraphqlOptions, Introspection};
pub use service::GraphqlService;

/// Re-exported so users of the crate need not depend on `async-graphql` to
/// build a request or read a response.
pub use async_graphql::{Request, Response};
