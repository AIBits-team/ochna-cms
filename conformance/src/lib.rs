//! The Phase 2 conformance suite: "the three protocols agree".
//!
//! One protocol-neutral [`scenario`] format; every scenario is played through
//! REST, GraphQL and SOAP (1.1 and 1.2) against a real in-process `ochna-server`
//! node and PostgreSQL ([`run`]), the normalised outcomes and post-states are
//! compared ([`normalise`]), by-design differences are declared per step, and a
//! markdown [`report`] says what agrees. See `conformance/README.md`.

pub mod catalog;
pub mod exec;
pub mod normalise;
pub mod report;
pub mod run;
pub mod scenario;
pub mod world;
