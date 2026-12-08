//! Connecting to the flex database over TCP or a Unix domain socket.
//!
//! sqlx (built without TLS, like the rest of the workspace) understands:
//!
//! * `postgres://user@127.0.0.1:5432/flex` - TCP;
//! * `postgres://user@%2Fvar%2Frun%2Fpostgresql:5432/flex` - socket directory
//!   percent-encoded in the host part;
//! * `postgres:///flex?host=/var/run/postgresql&port=5432` - socket directory in
//!   the `host` parameter;
//! * `postgres:flex?host=/var/run/postgresql` - the libpq form without `//`
//!   (normalised by [`ochna_db::normalize_database_url`]).
//!
//! A host that starts with `/` is a socket directory; the socket file is
//! `<dir>/.s.PGSQL.<port>`, so the port in the URL must be the server's port
//! (default 5432) even though no TCP is involved.

use std::{path::PathBuf, str::FromStr, time::Duration};

use ochna_core::{Error, Result as CoreResult};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};

use crate::config::FlexConfig;

/// How the flex database is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    Tcp { host: String, port: u16 },
    Unix { socket: PathBuf },
}

impl std::fmt::Display for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Transport::Tcp { host, port } => write!(f, "tcp {host}:{port}"),
            Transport::Unix { socket } => write!(f, "unix {}", socket.display()),
        }
    }
}

/// Parse `url` the way [`connect`] will, without connecting.
pub fn parse_url(url: &str) -> CoreResult<PgConnectOptions> {
    PgConnectOptions::from_str(&ochna_db::normalize_database_url(url))
        .map_err(|e| Error::Config(format!("invalid flex database URL: {e}")))
}

/// The transport a URL selects.
pub fn transport_of(opts: &PgConnectOptions) -> Transport {
    match opts.get_socket() {
        Some(socket) => Transport::Unix {
            socket: socket.clone(),
        },
        None => Transport::Tcp {
            host: opts.get_host().to_string(),
            port: opts.get_port(),
        },
    }
}

/// Open the pool and (unless disabled) apply the embedded migrations.
pub async fn connect(cfg: &FlexConfig) -> CoreResult<PgPool> {
    let opts = parse_url(&cfg.database_url)?;
    let pool = pool_with(opts, cfg.max_connections, cfg.acquire_timeout).await?;
    if cfg.migrate {
        migrate(&pool).await?;
    }
    Ok(pool)
}

pub(crate) async fn pool_with(
    opts: PgConnectOptions,
    max: u32,
    acquire_timeout: Duration,
) -> CoreResult<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(acquire_timeout)
        .connect_with(opts)
        .await?)
}

/// A pool that connects on first use: no I/O here, so a node can start while
/// the flex database is down. The caller applies the migrations
/// ([`migrate`]) once the database answers.
pub fn lazy_pool(cfg: &FlexConfig) -> CoreResult<PgPool> {
    let opts = parse_url(&cfg.database_url)?;
    Ok(PgPoolOptions::new()
        .max_connections(cfg.max_connections)
        .acquire_timeout(cfg.acquire_timeout)
        .connect_lazy_with(opts))
}

/// Apply the flex migrations (idempotent, serialised by sqlx's advisory lock).
pub async fn migrate(pool: &PgPool) -> CoreResult<()> {
    sqlx::migrate!("./migrations")
        .run(pool)
        .await
        .map_err(|e| Error::Internal(format!("flex migration failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(url: &str) -> Transport {
        transport_of(&parse_url(url).unwrap())
    }

    #[test]
    fn url_forms_select_the_transport() {
        assert_eq!(
            t("postgres://u@10.0.0.5:6000/flex"),
            Transport::Tcp {
                host: "10.0.0.5".into(),
                port: 6000
            }
        );
        let unix = |p: &str| Transport::Unix { socket: p.into() };
        assert_eq!(
            t("postgres:///flex?host=/var/run/postgresql&port=5433"),
            unix("/var/run/postgresql")
        );
        assert_eq!(
            t("postgres://u@%2Fvar%2Frun%2Fpostgresql/flex"),
            unix("/var/run/postgresql")
        );
        assert_eq!(
            t("postgres:flex?host=/var/run/postgresql"),
            unix("/var/run/postgresql")
        );
        assert!(parse_url("not a url").is_err());
    }

    #[test]
    fn the_database_name_survives_every_form() {
        for u in [
            "postgres:///flex?host=/tmp",
            "postgres://u@%2Ftmp/flex",
            "postgres:flex?host=/tmp",
            "postgres://u@h/flex",
        ] {
            assert_eq!(parse_url(u).unwrap().get_database(), Some("flex"), "{u}");
        }
    }
}
