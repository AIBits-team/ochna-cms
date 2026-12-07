//! The Ochna HTTP server as a library, so integration tests can run several
//! in-process nodes against one database.

pub mod api;
pub mod error;

use axum::Router;
use ochna_core::{Config, Result};
use ochna_schema::{
    SchemaService,
    sync::{self, SyncConfig, SyncTasks},
};
use sqlx::PgPool;

/// A running node: schema service + background sync + HTTP router.
/// Dropping it stops the background sync tasks.
pub struct Node {
    pub service: SchemaService,
    pub router: Router,
    _sync: SyncTasks,
}

impl Node {
    /// Connect, run registry migrations, load the snapshot, start the
    /// listener/poller and build the router.
    pub async fn start(cfg: &Config) -> Result<Node> {
        let pool = ochna_db::connect(&cfg.database_url, cfg.db_max_connections).await?;
        Node::start_with_pool(
            pool,
            cfg.node_id.clone(),
            SyncConfig {
                debounce: cfg.sync_debounce,
                poll_interval: cfg.sync_poll_interval,
            },
        )
        .await
    }

    /// Like [`Node::start`] with an existing pool (used by tests).
    pub async fn start_with_pool(
        pool: PgPool,
        node_id: String,
        sync_cfg: SyncConfig,
    ) -> Result<Node> {
        ochna_db::run_migrations(&pool).await?;
        let service = SchemaService::start(pool, node_id).await?;
        let sync = sync::spawn(service.clone(), sync_cfg);
        let router = api::router(service.clone());
        Ok(Node {
            service,
            router,
            _sync: sync,
        })
    }
}
