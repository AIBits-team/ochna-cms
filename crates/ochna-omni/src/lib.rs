//! Omnichannel publishing for Ochna CMS (ADR-014): publish one post to
//! Telegram, a Facebook Page and Mastodon, once each, with approvals, retries
//! and rate limits.
//!
//! * [`Omni`] is the engine: channels (connected accounts with encrypted
//!   credentials, [`vault`]), posts (content + targets, approved by someone
//!   with the publish ability, [`authz`]) and deliveries (one row per post
//!   and channel, a state machine claimed with `FOR UPDATE SKIP LOCKED`).
//! * [`Channel`] is the adapter contract; [`adapters`] has Telegram, Facebook
//!   and Mastodon.
//! * [`Omni::tick`] / [`Omni::spawn_worker`] run the scheduler.
//! * With the `test-support` feature, [`testing`] has faithful mock servers of
//!   the three platforms with fault injection.
//!
//! The crate has no dependency on `ochna-server`: the server mounts it (routes
//! and a background worker), and a separate service role can run
//! [`Omni::spawn_worker`] alone later (ADR-004).

pub mod adapters;
pub mod authz;
pub mod backoff;
pub mod channel;
pub mod config;
pub mod error;
pub mod http;
mod migrate;
pub mod model;
mod service;
pub mod urlcheck;
pub mod vault;
mod worker;

#[cfg(feature = "test-support")]
pub mod testing;

pub use authz::{Access, CHANNELS, POSTS, PUBLISH};
pub use channel::{
    AccountInfo, Capabilities, Channel, ChannelError, ErrorClass, Kind, Media, PublishRequest,
    Published, Transport,
};
pub use config::{OmniConfig, OmniSettings};
pub use error::{OmniError, Result};
pub use migrate::{STEPS as MIGRATION_STEPS, Step as MigrationStep, checksum, migrate};
pub use model::*;
pub use service::{Omni, actions};
pub use vault::Vault;
pub use worker::WorkerHandle;
