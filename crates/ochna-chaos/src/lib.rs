//! The chaos harness: three real `ochna-server` processes against one
//! PostgreSQL (plus a second one for Flex), a load generator over REST,
//! GraphQL and SOAP whose client keeps a ledger of every write, a fault
//! injector and a verifier. See `docs/resilience.md` and ADR-016.

pub mod api;
pub mod cluster;
pub mod http;
pub mod ledger;
pub mod load;
pub mod model;
pub mod pg;
pub mod plan;
pub mod rng;
pub mod run;
pub mod schema;
pub mod state;
pub mod verify;

pub use plan::{FaultKind, Profile};
pub use run::{Config, Report, run};
