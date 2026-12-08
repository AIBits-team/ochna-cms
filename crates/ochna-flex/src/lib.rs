//! Flex service foundation: an EAV (entity-attribute-value) storage engine for
//! schema-flexible collections. See `docs/adr/008-flex-eav-service.md`.
//!
//! * [`FlexStore`] executes the same Operation IR and [`ochna_query::Scope`] as
//!   the typed-table path, against typed value tables with an optional JSONB
//!   projection, and manages the versioned attribute registry.
//! * [`FlexConfig`] / [`connect`]: the flex database over TCP or a Unix socket.

pub mod compile;
pub mod config;
pub mod connect;
pub mod error;
pub mod registry;
pub mod store;
pub mod value;

pub use config::FlexConfig;
pub use connect::{Transport, connect, lazy_pool, migrate, parse_url, transport_of};
pub use error::{QueryError, Result};
pub use registry::{AttributeDef, AttributeVersion, CollectionMeta};
pub use store::{
    AttributePatch, AttributeSpec, CollectionOptions, FlexStore, Promotion, REGISTRY_CHANNEL,
};
