use std::{str::FromStr, time::Duration};

use ochna_core::{Error, Result};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};

/// Make the unix-socket URL form accepted by libpq usable by sqlx.
///
/// libpq-style URLs such as `postgres:dbname?host=/var/run/postgresql` have no
/// `//` authority, which makes the `url` crate treat them as "cannot-be-a-base"
/// and drop the database name. Inserting an empty authority (`postgres:///dbname?...`)
/// yields the equivalent form sqlx understands. Normal `postgres://host/db` URLs
/// pass through unchanged.
pub fn normalize_database_url(url: &str) -> String {
    let url = url.trim();
    for scheme in ["postgres:", "postgresql:"] {
        if let Some(rest) = url.strip_prefix(scheme)
            && !rest.starts_with('/')
        {
            return format!("{scheme}///{rest}");
        }
    }
    url.to_string()
}

/// How long a request waits for a pooled connection before it fails
/// (`OCHNA_DB_ACQUIRE_TIMEOUT_MS`). A restart of PostgreSQL usually takes a
/// few seconds, so requests that arrive meanwhile can still be served when it
/// is back; a request must not hang for longer than a client would wait.
pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a starting node waits for an unreachable database before it gives up
/// (`OCHNA_DB_CONNECT_WAIT_SECS`).
pub const DEFAULT_CONNECT_WAIT: Duration = Duration::from_secs(30);

/// Pool settings.
#[derive(Debug, Clone, Copy)]
pub struct PoolSettings {
    pub max_connections: u32,
    pub acquire_timeout: Duration,
    /// How long to keep trying while the database cannot be reached at
    /// startup (zero: fail at once).
    pub connect_wait: Duration,
}

impl PoolSettings {
    pub fn new(max_connections: u32) -> Self {
        PoolSettings {
            max_connections,
            acquire_timeout: DEFAULT_ACQUIRE_TIMEOUT,
            connect_wait: Duration::ZERO,
        }
    }
}

/// Whether `e` says the database cannot be reached or refuses new work right
/// now (as opposed to a bad statement): a lost or refused connection, a pool
/// that could not hand out a connection in time, a server that is shutting down
/// or starting up, too many connections. Clients should retry such errors.
pub fn is_unavailable(e: &sqlx::Error) -> bool {
    match e {
        sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::WorkerCrashed => true,
        sqlx::Error::Database(db) => db.code().is_some_and(|c| {
            // 08 connection exception, 53300 too many connections,
            // 57P01 admin shutdown, 57P02 crash shutdown, 57P03 cannot connect now
            c.starts_with("08") || matches!(c.as_ref(), "53300" | "57P01" | "57P02" | "57P03")
        }),
        _ => false,
    }
}

/// Create a connection pool. Supports TCP URLs and unix sockets
/// (`postgres:dbname?host=/var/run/postgresql`).
pub async fn connect(database_url: &str, max_connections: u32) -> Result<PgPool> {
    connect_with(database_url, PoolSettings::new(max_connections)).await
}

/// [`connect`] with explicit settings. While the database cannot be reached
/// the attempt is repeated (backoff up to 2 s) for `connect_wait`, so a node
/// started a moment before its database (or during a restart of it) comes up
/// instead of exiting.
pub async fn connect_with(database_url: &str, settings: PoolSettings) -> Result<PgPool> {
    let normalized = normalize_database_url(database_url);
    let options = PgConnectOptions::from_str(&normalized)
        .map_err(|e| Error::Config(format!("invalid DATABASE_URL: {e}")))?;
    let deadline = tokio::time::Instant::now() + settings.connect_wait;
    let mut delay = Duration::from_millis(250);
    loop {
        let attempt = PgPoolOptions::new()
            .max_connections(settings.max_connections)
            .acquire_timeout(settings.acquire_timeout)
            .connect_with(options.clone())
            .await;
        match attempt {
            Ok(pool) => return Ok(pool),
            Err(e) if is_unavailable(&e) && tokio::time::Instant::now() < deadline => {
                tracing::warn!(error = %e, "database not reachable yet; retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(2));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Apply the embedded registry migrations (idempotent; sqlx serialises
/// concurrent runners with its own advisory lock, so nodes can start together).
pub async fn run_migrations(pool: &PgPool) -> Result<()> {
    sqlx::migrate!("./migrations")
        .run(pool)
        .await
        .map_err(|e| Error::Internal(format!("registry migration failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_socket_form_is_normalised() {
        assert_eq!(
            normalize_database_url("postgres:dbname?host=/var/run/postgresql"),
            "postgres:///dbname?host=/var/run/postgresql"
        );
        assert_eq!(
            normalize_database_url("postgresql:dbname"),
            "postgresql:///dbname"
        );
    }

    #[test]
    fn tcp_urls_pass_through() {
        let u = "postgres://u:p@localhost:5432/db";
        assert_eq!(normalize_database_url(u), u);
        assert_eq!(
            normalize_database_url("postgres:///db?host=/tmp"),
            "postgres:///db?host=/tmp"
        );
    }

    #[test]
    fn normalised_socket_url_parses_with_database_and_socket() {
        let opts = PgConnectOptions::from_str(&normalize_database_url(
            "postgres:ochna?host=/var/run/postgresql",
        ))
        .unwrap();
        assert_eq!(opts.get_database(), Some("ochna"));
        assert!(opts.get_socket().is_some());
    }
}
