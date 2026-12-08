//! Engine configuration (`OCHNA_OMNI_*`, see docs/configuration.md).

use std::time::Duration;

use crate::vault::Vault;

/// Real platform endpoints; tests and local demos override them.
pub const TELEGRAM_API_BASE: &str = "https://api.telegram.org";
pub const FACEBOOK_GRAPH_BASE: &str = "https://graph.facebook.com";
/// Graph API version used for Facebook calls (the version of the examples in
/// Meta's Pages API publishing guide when this was written; Meta supports a
/// version for at least two years, so check it when upgrading).
pub const FACEBOOK_API_VERSION: &str = "v25.0";

#[derive(Debug, Clone)]
pub struct OmniConfig {
    /// How often an idle worker looks for due deliveries (a `NOTIFY` wakes it earlier).
    pub poll_interval: Duration,
    /// How long a worker owns a delivery in state `sending`; after that the
    /// delivery is recovered as "outcome unknown".
    pub lease: Duration,
    /// Deliveries a node processes at the same time.
    pub concurrency: usize,
    /// Attempts before a delivery fails (rate limit answers do not count).
    pub max_attempts: i32,
    pub backoff_base: Duration,
    pub backoff_cap: Duration,
    /// A delivery older than this past its scheduled time is not published.
    pub max_age: Duration,
    /// Timeout of one call to a platform.
    pub request_timeout: Duration,
    /// Default per-channel rate limit (messages per minute), per platform kind
    /// when the channel does not set one.
    pub default_rate_per_minute: Option<u32>,
    /// Allow `http://` and loopback / private addresses for URLs that come
    /// from API clients (Mastodon instance, media). Off in production.
    pub allow_insecure_urls: bool,
    pub telegram_api_base: String,
    pub facebook_graph_base: String,
    pub facebook_api_version: String,
    /// Delay between polls while Mastodon processes an uploaded media file.
    pub media_poll_interval: Duration,
    /// Largest media file downloaded for Mastodon.
    pub max_media_bytes: usize,
}

impl Default for OmniConfig {
    fn default() -> Self {
        OmniConfig {
            poll_interval: Duration::from_secs(5),
            lease: Duration::from_secs(300),
            concurrency: 4,
            max_attempts: 8,
            backoff_base: Duration::from_secs(30),
            backoff_cap: Duration::from_secs(3600),
            max_age: Duration::from_secs(24 * 3600),
            request_timeout: Duration::from_secs(30),
            default_rate_per_minute: None,
            allow_insecure_urls: false,
            telegram_api_base: TELEGRAM_API_BASE.into(),
            facebook_graph_base: FACEBOOK_GRAPH_BASE.into(),
            facebook_api_version: FACEBOOK_API_VERSION.into(),
            media_poll_interval: Duration::from_secs(2),
            max_media_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Everything the server needs to start the engine, from the environment.
#[derive(Debug, Clone)]
pub struct OmniSettings {
    pub vault: Vault,
    pub config: OmniConfig,
    /// Run the delivery worker in this process.
    pub worker: bool,
}

fn secs(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: Duration,
) -> Result<Duration, String> {
    match get(key).filter(|s| !s.trim().is_empty()) {
        None => Ok(default),
        Some(raw) => raw
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .map(Duration::from_secs)
            .ok_or_else(|| format!("{key} must be a positive number of seconds, got '{raw}'")),
    }
}

fn number<T: std::str::FromStr + PartialOrd + From<u8>>(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: T,
) -> Result<T, String> {
    match get(key).filter(|s| !s.trim().is_empty()) {
        None => Ok(default),
        Some(raw) => raw
            .trim()
            .parse::<T>()
            .ok()
            .filter(|n| *n >= T::from(1))
            .ok_or_else(|| format!("{key} must be a positive number, got '{raw}'")),
    }
}

fn flag(get: &impl Fn(&str) -> Option<String>, key: &str, default: bool) -> bool {
    match get(key).as_deref().map(|s| s.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
        Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

impl OmniSettings {
    /// `None` when `OCHNA_OMNI_SECRET_KEY` is not set (publishing is off) or
    /// `OCHNA_OMNI_ENABLED` is false. A key that is set but unusable is an
    /// error: starting without the vault would lose the credentials.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        if !flag(&get, "OCHNA_OMNI_ENABLED", true) {
            return Ok(None);
        }
        let Some(key) = get("OCHNA_OMNI_SECRET_KEY").filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        let previous = get("OCHNA_OMNI_SECRET_KEY_PREVIOUS").unwrap_or_default();
        let vault = Vault::new(&key, previous.split(',').filter(|s| !s.trim().is_empty()))
            .map_err(|e| format!("OCHNA_OMNI_SECRET_KEY: {e}"))?;
        let d = OmniConfig::default();
        let config = OmniConfig {
            poll_interval: secs(&get, "OCHNA_OMNI_POLL_SECS", d.poll_interval)?,
            lease: secs(&get, "OCHNA_OMNI_LEASE_SECS", d.lease)?,
            concurrency: number(&get, "OCHNA_OMNI_CONCURRENCY", d.concurrency)?,
            max_attempts: number(&get, "OCHNA_OMNI_MAX_ATTEMPTS", d.max_attempts)?,
            backoff_base: secs(&get, "OCHNA_OMNI_BACKOFF_BASE_SECS", d.backoff_base)?,
            backoff_cap: secs(&get, "OCHNA_OMNI_BACKOFF_MAX_SECS", d.backoff_cap)?,
            max_age: secs(&get, "OCHNA_OMNI_MAX_AGE_SECS", d.max_age)?,
            request_timeout: secs(&get, "OCHNA_OMNI_REQUEST_TIMEOUT_SECS", d.request_timeout)?,
            default_rate_per_minute: get("OCHNA_OMNI_RATE_PER_MINUTE")
                .filter(|s| !s.trim().is_empty())
                .map(|_| number::<u32>(&get, "OCHNA_OMNI_RATE_PER_MINUTE", 1))
                .transpose()?,
            allow_insecure_urls: flag(&get, "OCHNA_OMNI_ALLOW_INSECURE_URLS", false),
            telegram_api_base: get("OCHNA_OMNI_TELEGRAM_API_BASE")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(d.telegram_api_base),
            facebook_graph_base: get("OCHNA_OMNI_FACEBOOK_GRAPH_BASE")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(d.facebook_graph_base),
            facebook_api_version: get("OCHNA_OMNI_FACEBOOK_API_VERSION")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(d.facebook_api_version),
            media_poll_interval: d.media_poll_interval,
            max_media_bytes: number(&get, "OCHNA_OMNI_MAX_MEDIA_BYTES", d.max_media_bytes)?,
        };
        if config.backoff_cap < config.backoff_base {
            return Err(
                "OCHNA_OMNI_BACKOFF_MAX_SECS must be at least OCHNA_OMNI_BACKOFF_BASE_SECS".into(),
            );
        }
        Ok(Some(OmniSettings {
            vault,
            config,
            worker: flag(&get, "OCHNA_OMNI_WORKER", true),
        }))
    }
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

    const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";

    #[test]
    fn off_without_a_key_and_when_disabled() {
        assert!(OmniSettings::from_lookup(lookup(&[])).unwrap().is_none());
        assert!(
            OmniSettings::from_lookup(lookup(&[
                ("OCHNA_OMNI_SECRET_KEY", KEY),
                ("OCHNA_OMNI_ENABLED", "false")
            ]))
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn a_bad_key_is_an_error_and_never_echoed() {
        let err =
            OmniSettings::from_lookup(lookup(&[("OCHNA_OMNI_SECRET_KEY", "too-short-secret")]))
                .unwrap_err();
        assert!(err.contains("OCHNA_OMNI_SECRET_KEY"));
        assert!(!err.contains("too-short-secret"));
    }

    #[test]
    fn defaults_and_overrides() {
        let s = OmniSettings::from_lookup(lookup(&[("OCHNA_OMNI_SECRET_KEY", KEY)]))
            .unwrap()
            .unwrap();
        assert!(s.worker);
        assert_eq!(s.config.max_attempts, 8);
        assert_eq!(s.config.telegram_api_base, TELEGRAM_API_BASE);
        let s = OmniSettings::from_lookup(lookup(&[
            ("OCHNA_OMNI_SECRET_KEY", KEY),
            ("OCHNA_OMNI_WORKER", "off"),
            ("OCHNA_OMNI_MAX_ATTEMPTS", "3"),
            ("OCHNA_OMNI_RATE_PER_MINUTE", "10"),
        ]))
        .unwrap()
        .unwrap();
        assert!(!s.worker);
        assert_eq!(s.config.max_attempts, 3);
        assert_eq!(s.config.default_rate_per_minute, Some(10));
        assert!(
            OmniSettings::from_lookup(lookup(&[
                ("OCHNA_OMNI_SECRET_KEY", KEY),
                ("OCHNA_OMNI_MAX_ATTEMPTS", "0")
            ]))
            .is_err()
        );
    }
}
