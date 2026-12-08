//! The Ochna HTTP server as a library, so integration tests can run several
//! in-process nodes against one database.
//!
//! Layout: [`routes`] are thin REST handlers, [`enforce`] is the single point
//! where permissions meet `ochna-query` (ADR-003), [`extract`] authenticates
//! requests, [`openapi`] renders the live API description.

pub mod audit;
pub mod budget;
pub mod changesets;
pub mod config;
pub mod enforce;
pub mod error;
pub mod extract;
pub mod flex;
pub mod graphql;
pub mod mcp;
pub mod openapi;
pub mod routes;
pub mod state;

use std::time::Duration;

use axum::Router;
use ochna_auth::{AuthService, ListenerHandle};
use ochna_core::{Config, Error, Result};
use ochna_schema::{
    SchemaService,
    sync::{self, SyncConfig, SyncTasks},
};
use sqlx::PgPool;

pub use config::{AdminBootstrap, CorsPolicy, SchedulerOptions, ServerOptions};
pub use state::AppState;

/// Fallback reload interval of the permission policy (changes normally arrive
/// through `NOTIFY` within milliseconds).
const POLICY_FALLBACK_POLL: Duration = Duration::from_secs(30);
/// How often expired refresh tokens are deleted.
const TOKEN_PURGE_INTERVAL: Duration = Duration::from_secs(3600);

fn auth_err(e: ochna_auth::AuthError) -> Error {
    match e {
        ochna_auth::AuthError::Database(e) => Error::Database(e),
        other => Error::Config(other.to_string()),
    }
}

/// How long the server keeps serving requests that are already in flight after
/// SIGTERM/SIGINT before it exits anyway (`OCHNA_SHUTDOWN_GRACE_SECS`).
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// Run `serve` (a server whose graceful shutdown is wired to the same event as
/// `signalled`), but stop waiting for it `grace` after `signalled` fires: a
/// request that never finishes must not keep the process alive forever.
/// `None`: the grace period ran out.
pub async fn with_shutdown_deadline<T>(
    serve: impl std::future::Future<Output = T>,
    signalled: impl std::future::Future<Output = ()>,
    grace: Duration,
) -> Option<T> {
    tokio::pin!(serve);
    tokio::select! {
        r = &mut serve => Some(r),
        () = async { signalled.await; tokio::time::sleep(grace).await } => None,
    }
}

/// Deletes expired refresh tokens now and then; stops when dropped.
struct PurgeTask(tokio::task::JoinHandle<()>);

impl Drop for PurgeTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs the scheduler (publish / unpublish on schedule); stops when dropped.
struct SchedulerTask(Option<tokio::task::JoinHandle<()>>);

impl Drop for SchedulerTask {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            t.abort();
        }
    }
}

/// A running node: schema service + auth + background tasks + HTTP router.
/// Dropping it stops the background tasks.
pub struct Node {
    pub service: SchemaService,
    pub auth: AuthService,
    /// The change set service of this node (tests use it directly to set an
    /// author's autonomy level, which the REST layer takes from the account).
    pub changesets: ochna_changeset::ChangeSetService,
    /// The omnichannel publishing engine, when configured.
    pub omni: Option<ochna_omni::Omni>,
    pub router: Router,
    /// This node's enforcement point (tests drive the scheduler through it).
    pub enforcer: enforce::Enforcer,
    _scheduler: SchedulerTask,
    _sync: SyncTasks,
    _policy: ListenerHandle,
    _purge: PurgeTask,
    _omni_worker: Option<ochna_omni::WorkerHandle>,
}

impl Node {
    /// Connect, run all migrations, load the snapshot and the policy, create
    /// the first administrator if configured, start the listeners and build
    /// the router.
    pub async fn start(cfg: &Config, opts: ServerOptions) -> Result<Node> {
        let pool = ochna_db::connect_with(
            &cfg.database_url,
            ochna_db::PoolSettings {
                max_connections: cfg.db_max_connections,
                acquire_timeout: cfg.db_acquire_timeout,
                connect_wait: cfg.db_connect_wait,
            },
        )
        .await?;
        Node::start_with_pool(
            pool,
            cfg.node_id.clone(),
            SyncConfig {
                debounce: cfg.sync_debounce,
                poll_interval: cfg.sync_poll_interval,
                lease: cfg.schema_lease,
            },
            opts,
        )
        .await
    }

    /// Like [`Node::start`] with an existing pool (used by tests).
    pub async fn start_with_pool(
        pool: PgPool,
        node_id: String,
        sync_cfg: SyncConfig,
        opts: ServerOptions,
    ) -> Result<Node> {
        ochna_db::run_migrations(&pool).await?;
        ochna_audit::migrate(&pool).await.map_err(|e| match e {
            ochna_audit::AuditError::Database(e) => Error::Database(e),
            other => Error::Config(other.to_string()),
        })?;
        let auth = AuthService::init(pool.clone(), opts.auth.clone())
            .await
            .map_err(auth_err)?;
        ochna_changeset::migrate(&pool)
            .await
            .map_err(|e| Error::Config(format!("change set migrations: {e}")))?;
        let policy = auth
            .policy()
            .start_listener(&pool, POLICY_FALLBACK_POLL)
            .await
            .map_err(auth_err)?;
        if let Some(admin) = &opts.admin {
            let outcome = auth
                .bootstrap_admin(&admin.email, &admin.password)
                .await
                .map_err(auth_err)?;
            match outcome.created_user {
                Some(u) => tracing::info!(email = %u.email, "created the first administrator"),
                None => tracing::debug!("users exist, administrator bootstrap skipped"),
            }
        }
        let purge = {
            let auth = auth.clone();
            PurgeTask(tokio::spawn(async move {
                let mut tick = tokio::time::interval(TOKEN_PURGE_INTERVAL);
                loop {
                    tick.tick().await;
                    if let Err(e) = auth.purge_expired_tokens().await {
                        tracing::warn!(error = %e, "purging expired tokens failed");
                    }
                }
            }))
        };

        let mut service = SchemaService::start(pool, node_id)
            .await?
            .with_lease(sync_cfg.lease);
        // The flex database is opened only when configured. A node starts
        // even when it is down (flex requests answer 503 until it is back).
        let flex = match &opts.flex {
            Some(cfg) => Some(flex::FlexRuntime::connect(cfg, &service).await?),
            None => None,
        };
        if let Some(flex) = &flex {
            service = service.with_flex_hook(flex.clone());
        }
        let sync = sync::spawn(service.clone(), sync_cfg);
        let (omni, omni_worker) = match &opts.omni {
            Some(settings) => {
                let engine = ochna_omni::Omni::start(
                    service.pool().clone(),
                    settings.vault.clone(),
                    settings.config.clone(),
                )
                .await
                .map_err(|e| Error::Config(format!("omnichannel publishing: {e}")))?;
                let worker = settings
                    .worker
                    .then(|| engine.spawn_worker(service.node_id().to_string()));
                (Some(engine), worker)
            }
            None => (None, None),
        };
        let state = AppState::new(service.clone(), auth.clone())
            .with_omni(omni.clone(), omni_worker.is_some())
            .with_flex(flex)
            .with_graphql(opts.graphql.clone())
            .with_soap(opts.soap.clone())
            .with_mcp(opts.mcp.clone())
            .with_request_timeout(opts.request_timeout);
        let changesets = state.changesets.clone();
        let enforcer = state.enforcer();
        let scheduler = SchedulerTask(opts.scheduler.interval.map(|every| {
            let (enforcer, batch) = (enforcer.clone(), opts.scheduler.batch);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(every);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tick.tick().await;
                    match enforcer.run_scheduled(chrono::Utc::now(), batch).await {
                        Ok(run) if run.total() > 0 => tracing::info!(
                            published = run.published,
                            unpublished = run.unpublished,
                            "scheduled publishing"
                        ),
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = ?e, "scheduled publishing failed"),
                    }
                }
            })
        }));
        let router = routes::router(state, &opts.cors, opts.body_limit);
        Ok(Node {
            service,
            auth,
            changesets,
            omni,
            router,
            enforcer,
            _scheduler: scheduler,
            _sync: sync,
            _policy: policy,
            _purge: purge,
            _omni_worker: omni_worker,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_server_that_will_not_drain_is_abandoned_after_the_grace_period() {
        let started = std::time::Instant::now();
        let r = with_shutdown_deadline(
            std::future::pending::<()>(),
            std::future::ready(()),
            Duration::from_millis(100),
        )
        .await;
        assert!(r.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
        // a server that finishes in time returns its result
        let r = with_shutdown_deadline(
            async { 7 },
            std::future::pending::<()>(),
            Duration::from_millis(100),
        )
        .await;
        assert_eq!(r, Some(7));
    }
}
