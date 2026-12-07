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
    axum::serve(
        listener,
        node.router
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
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
