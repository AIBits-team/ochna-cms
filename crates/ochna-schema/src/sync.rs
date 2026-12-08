//! Cross-node schema propagation.
//!
//! Two cooperating tasks per node:
//!
//! * **listener** — a dedicated `PgListener` connection on `ochna_schema`.
//!   Every notification pokes a `Notify`; after a (re)connect it pokes once too,
//!   because notifications sent while disconnected are lost. `PgListener`
//!   reconnects by itself when the connection drops (and says so only through
//!   `try_recv` returning `None`), so that is the signal to poke on.
//! * **refresher** — wakes on a poke (after a debounce so bursts coalesce into
//!   one reload) or on a fixed poll interval (the safety net when LISTEN/NOTIFY
//!   is unavailable, e.g. behind a transaction-pooling proxy), compares the
//!   database version with the live snapshot and reloads only if behind.

use std::{sync::Arc, time::Duration};

use sqlx::{PgPool, postgres::PgListener};
use tokio::{sync::Notify, task::JoinHandle, time};
use tracing::{debug, error, info, warn};

use crate::service::{NOTIFY_CHANNEL, SchemaService};

#[derive(Debug, Clone, Copy)]
pub struct SyncConfig {
    pub debounce: Duration,
    pub poll_interval: Duration,
    /// Longest a node serves requests without comparing its schema version
    /// with the database's ([`SchemaService::ensure_fresh`]); zero: never.
    pub lease: Duration,
}

impl Default for SyncConfig {
    fn default() -> Self {
        SyncConfig {
            debounce: Duration::from_millis(100),
            poll_interval: Duration::from_secs(5),
            lease: Duration::from_secs(1),
        }
    }
}

/// Handle to the background sync tasks; they are aborted on drop.
pub struct SyncTasks {
    tasks: Vec<JoinHandle<()>>,
}

impl SyncTasks {
    pub fn abort(&self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Drop for SyncTasks {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Start the listener and refresher for `service`.
pub fn spawn(service: SchemaService, cfg: SyncConfig) -> SyncTasks {
    let wake = Arc::new(Notify::new());
    let listener = tokio::spawn(listen_loop(service.pool().clone(), Arc::clone(&wake)));
    let refresher = tokio::spawn(refresh_loop(service, cfg, wake));
    SyncTasks {
        tasks: vec![listener, refresher],
    }
}

async fn listen_loop(pool: PgPool, wake: Arc<Notify>) {
    let mut backoff = Duration::from_millis(250);
    loop {
        match connect_listener(&pool).await {
            Ok(mut listener) => {
                backoff = Duration::from_millis(250);
                info!(channel = NOTIFY_CHANNEL, "schema listener connected");
                // Catch up on anything missed while we were not listening.
                wake.notify_one();
                loop {
                    match listener.try_recv().await {
                        Ok(Some(n)) => {
                            debug!(payload = n.payload(), "schema notification");
                            wake.notify_one();
                        }
                        Ok(None) => {
                            // The connection was lost and re-established under us:
                            // notifications in between are gone, catch up from the table.
                            warn!("schema listener reconnected; checking the schema version");
                            wake.notify_one();
                        }
                        Err(e) => {
                            warn!(error = %e, "schema listener lost; reconnecting");
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                error!(error = %e, "cannot start schema listener; retrying (polling continues)");
            }
        }
        time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(10));
    }
}

async fn connect_listener(pool: &PgPool) -> Result<PgListener, sqlx::Error> {
    let mut l = PgListener::connect_with(pool).await?;
    l.listen(NOTIFY_CHANNEL).await?;
    Ok(l)
}

async fn refresh_loop(service: SchemaService, cfg: SyncConfig, wake: Arc<Notify>) {
    let mut poll = time::interval(cfg.poll_interval);
    poll.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    poll.tick().await; // first tick fires immediately; the snapshot is fresh at start
    loop {
        tokio::select! {
            _ = wake.notified() => {
                // Debounce: let a burst of changes settle, then reload once.
                time::sleep(cfg.debounce).await;
            }
            _ = poll.tick() => {}
        }
        if let Err(e) = service.refresh_if_stale().await {
            warn!(error = %e, "schema refresh failed; will retry");
        }
    }
}
