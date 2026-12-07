//! Environment based configuration.
//!
//! | variable                  | default          | meaning                              |
//! |---------------------------|------------------|--------------------------------------|
//! | `DATABASE_URL`            | (required)       | `postgres://...` or unix socket form |
//! | `OCHNA_BIND`              | `127.0.0.1:8080` | HTTP listen address                  |
//! | `OCHNA_NODE_ID`           | random           | identifies this node in responses    |
//! | `OCHNA_DB_MAX_CONNECTIONS`| `10`             | pool size                            |
//! | `OCHNA_SYNC_DEBOUNCE_MS`  | `100`            | debounce before reloading a snapshot |
//! | `OCHNA_SYNC_POLL_MS`      | `5000`           | fallback version poll interval       |

use std::{net::SocketAddr, time::Duration};

use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub bind: SocketAddr,
    pub node_id: String,
    pub db_max_connections: u32,
    pub sync_debounce: Duration,
    pub sync_poll_interval: Duration,
}

impl Config {
    pub const DEFAULT_BIND: &'static str = "127.0.0.1:8080";

    /// Build a config with defaults for everything except the database URL.
    pub fn new(database_url: impl Into<String>) -> Self {
        Config {
            database_url: database_url.into(),
            bind: Self::DEFAULT_BIND.parse().expect("valid default bind"),
            node_id: default_node_id(),
            db_max_connections: 10,
            sync_debounce: Duration::from_millis(100),
            sync_poll_interval: Duration::from_millis(5000),
        }
    }

    /// Read configuration from the process environment.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Read configuration from an arbitrary key lookup (testable without
    /// touching the real environment).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let database_url = get("DATABASE_URL")
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| Error::Config("DATABASE_URL is required".into()))?;
        let mut cfg = Config::new(database_url);

        if let Some(bind) = get("OCHNA_BIND") {
            cfg.bind = bind
                .parse()
                .map_err(|e| Error::Config(format!("OCHNA_BIND '{bind}': {e}")))?;
        }
        if let Some(id) = get("OCHNA_NODE_ID").filter(|s| !s.trim().is_empty()) {
            cfg.node_id = id;
        }
        if let Some(n) = get("OCHNA_DB_MAX_CONNECTIONS") {
            cfg.db_max_connections = parse_num("OCHNA_DB_MAX_CONNECTIONS", &n)?;
        }
        if let Some(n) = get("OCHNA_SYNC_DEBOUNCE_MS") {
            cfg.sync_debounce = Duration::from_millis(parse_num("OCHNA_SYNC_DEBOUNCE_MS", &n)?);
        }
        if let Some(n) = get("OCHNA_SYNC_POLL_MS") {
            cfg.sync_poll_interval = Duration::from_millis(parse_num("OCHNA_SYNC_POLL_MS", &n)?);
        }
        Ok(cfg)
    }
}

fn parse_num<T: std::str::FromStr>(name: &str, raw: &str) -> Result<T> {
    raw.trim()
        .parse()
        .map_err(|_| Error::Config(format!("{name} must be a number, got '{raw}'")))
}

/// `node-` plus 8 hex chars of a process-unique value. No `uuid` dependency
/// needed here: pid + monotonic-ish clock is unique enough for a label.
fn default_node_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("node-{:08x}", nanos ^ std::process::id().rotate_left(16))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn database_url_is_required() {
        assert!(Config::from_lookup(lookup(&[])).is_err());
    }

    #[test]
    fn defaults_and_overrides() {
        let cfg = Config::from_lookup(lookup(&[
            ("DATABASE_URL", "postgres://x/y"),
            ("OCHNA_BIND", "0.0.0.0:9000"),
            ("OCHNA_NODE_ID", "a"),
            ("OCHNA_SYNC_DEBOUNCE_MS", "50"),
        ]))
        .unwrap();
        assert_eq!(cfg.bind.port(), 9000);
        assert_eq!(cfg.node_id, "a");
        assert_eq!(cfg.sync_debounce, Duration::from_millis(50));
        assert_eq!(cfg.sync_poll_interval, Duration::from_millis(5000));
    }

    #[test]
    fn bad_bind_is_rejected() {
        let r = Config::from_lookup(lookup(&[("DATABASE_URL", "x"), ("OCHNA_BIND", "nope")]));
        assert!(matches!(r, Err(Error::Config(_))));
    }
}
