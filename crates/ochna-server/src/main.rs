//! `ochna-server` binary. Configuration is entirely environment based, see
//! `ochna_core::config` and `ochna_server::config`.

use std::net::SocketAddr;

use ochna_core::Config;
use ochna_server::{Node, ServerOptions};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn")),
        )
        .init();

    let cfg = Config::from_env()?;
    let opts = ServerOptions::from_env()?;
    let node = Node::start(&cfg, opts).await?;

    let listener = tokio::net::TcpListener::bind(cfg.bind).await?;
    info!(
        bind = %cfg.bind,
        node_id = %cfg.node_id,
        version = node.service.handle().version(),
        "ochna-server listening"
    );
    let grace = std::env::var("OCHNA_SHUTDOWN_GRACE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(std::time::Duration::from_secs)
        .unwrap_or(ochna_server::DEFAULT_SHUTDOWN_GRACE);
    let (stop_tx, mut stop_for_server) = tokio::sync::watch::channel(false);
    let mut stop_for_deadline = stop_for_server.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = stop_tx.send(true);
    });
    let serve = axum::serve(
        listener,
        node.router
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = stop_for_server.wait_for(|stop| *stop).await;
        info!("shutdown requested: finishing the requests in flight");
    });
    let finished = ochna_server::with_shutdown_deadline(
        serve.into_future(),
        async move {
            let _ = stop_for_deadline.wait_for(|stop| *stop).await;
        },
        grace,
    )
    .await;
    match finished {
        Some(result) => result?,
        None => tracing::warn!(
            grace_secs = grace.as_secs(),
            "requests still in flight after the grace period; exiting anyway"
        ),
    }
    info!("shut down");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
