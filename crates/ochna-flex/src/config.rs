//! Environment configuration of the Flex service.
//!
//! | variable                       | default  | meaning |
//! |--------------------------------|----------|---------|
//! | `OCHNA_FLEX_DATABASE_URL`      | required | the flex database: TCP URL or Unix socket |
//! | `OCHNA_FLEX_DB_MAX_CONNECTIONS`| `10`     | pool size |
//! | `OCHNA_FLEX_REGISTRY_TTL_MS`   | `5000`   | longest a node trusts its cached attribute registry for reads |
//! | `OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS` | `2000` | longest a request waits for a flex connection (then `503`) |
//! | `OCHNA_FLEX_MIGRATE`           | `true`   | apply the embedded migrations at startup |

use std::time::Duration;

use ochna_core::{Error, Result};

#[derive(Debug, Clone)]
pub struct FlexConfig {
    pub database_url: String,
    pub max_connections: u32,
    pub registry_ttl: Duration,
    pub migrate: bool,
    /// How long a request waits for a pooled flex connection. Short on
    /// purpose: a flex database that is down must fail requests quickly.
    pub acquire_timeout: Duration,
}

impl FlexConfig {
    pub fn new(database_url: impl Into<String>) -> Self {
        FlexConfig {
            database_url: database_url.into(),
            max_connections: 10,
            registry_ttl: Duration::from_millis(5000),
            migrate: true,
            acquire_timeout: Duration::from_millis(2000),
        }
    }

    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let url = get("OCHNA_FLEX_DATABASE_URL")
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| Error::Config("OCHNA_FLEX_DATABASE_URL is required".into()))?;
        let mut cfg = FlexConfig::new(url);
        if let Some(n) = get("OCHNA_FLEX_DB_MAX_CONNECTIONS") {
            cfg.max_connections = parse_num("OCHNA_FLEX_DB_MAX_CONNECTIONS", &n)?;
            if cfg.max_connections == 0 {
                return Err(Error::Config(
                    "OCHNA_FLEX_DB_MAX_CONNECTIONS must be at least 1".into(),
                ));
            }
        }
        if let Some(n) = get("OCHNA_FLEX_REGISTRY_TTL_MS") {
            cfg.registry_ttl = Duration::from_millis(parse_num("OCHNA_FLEX_REGISTRY_TTL_MS", &n)?);
        }
        if let Some(n) = get("OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS") {
            cfg.acquire_timeout =
                Duration::from_millis(parse_num("OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS", &n)?);
            if cfg.acquire_timeout.is_zero() {
                return Err(Error::Config(
                    "OCHNA_FLEX_DB_ACQUIRE_TIMEOUT_MS must be greater than 0".into(),
                ));
            }
        }
        if let Some(v) = get("OCHNA_FLEX_MIGRATE") {
            cfg.migrate = match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" => true,
                "0" | "false" | "no" => false,
                _ => {
                    return Err(Error::Config(format!(
                        "OCHNA_FLEX_MIGRATE must be true or false, got '{v}'"
                    )));
                }
            };
        }
        Ok(cfg)
    }
}

fn parse_num<T: std::str::FromStr>(name: &str, raw: &str) -> Result<T> {
    raw.trim()
        .parse()
        .map_err(|_| Error::Config(format!("{name} must be a number, got '{raw}'")))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn url_is_required_and_defaults_apply() {
        assert!(FlexConfig::from_lookup(lookup(&[])).is_err());
        let c = FlexConfig::from_lookup(lookup(&[("OCHNA_FLEX_DATABASE_URL", "postgres://x/y")]))
            .unwrap();
        assert_eq!(c.max_connections, 10);
        assert_eq!(c.registry_ttl, Duration::from_millis(5000));
        assert!(c.migrate);
    }

    #[test]
    fn overrides_and_errors() {
        let c = FlexConfig::from_lookup(lookup(&[
            ("OCHNA_FLEX_DATABASE_URL", "postgres:///d?host=/tmp"),
            ("OCHNA_FLEX_DB_MAX_CONNECTIONS", "3"),
            ("OCHNA_FLEX_REGISTRY_TTL_MS", "50"),
            ("OCHNA_FLEX_MIGRATE", "no"),
        ]))
        .unwrap();
        assert_eq!(c.max_connections, 3);
        assert_eq!(c.registry_ttl, Duration::from_millis(50));
        assert!(!c.migrate);
        for (k, v) in [
            ("OCHNA_FLEX_DB_MAX_CONNECTIONS", "x"),
            ("OCHNA_FLEX_DB_MAX_CONNECTIONS", "0"),
            ("OCHNA_FLEX_REGISTRY_TTL_MS", "-1"),
            ("OCHNA_FLEX_MIGRATE", "maybe"),
        ] {
            assert!(
                FlexConfig::from_lookup(lookup(&[("OCHNA_FLEX_DATABASE_URL", "u"), (k, v)]))
                    .is_err(),
                "{k}={v}"
            );
        }
    }
}
