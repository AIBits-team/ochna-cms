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

/// Create a connection pool. Supports TCP URLs and unix sockets
/// (`postgres:dbname?host=/var/run/postgresql`).
pub async fn connect(database_url: &str, max_connections: u32) -> Result<PgPool> {
    let normalized = normalize_database_url(database_url);
    let options = PgConnectOptions::from_str(&normalized)
        .map_err(|e| Error::Config(format!("invalid DATABASE_URL: {e}")))?;
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await?;
    Ok(pool)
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
