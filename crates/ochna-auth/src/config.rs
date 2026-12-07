//! Configuration of the auth service.
//!
//! | variable                        | default | meaning                                  |
//! |---------------------------------|---------|------------------------------------------|
//! | `OCHNA_JWT_SECRET`              | (required) | HS256 key, at least 32 bytes          |
//! | `OCHNA_ACCESS_TOKEN_TTL_SECS`   | `900`   | access token lifetime                    |
//! | `OCHNA_REFRESH_TOKEN_TTL_SECS`  | `2592000` | refresh token lifetime (30 days)       |
//! | `OCHNA_LOGIN_MAX_FAILURES`      | `5`     | failed logins before throttling starts   |
//! | `OCHNA_LOGIN_BASE_DELAY_SECS`   | `5`     | first lockout; doubles per failure       |
//! | `OCHNA_LOGIN_MAX_DELAY_SECS`    | `900`   | cap of the lockout                       |
//! | `OCHNA_JWT_REVALIDATE`          | `false` | check the user in the DB on every JWT    |
//! | `OCHNA_AGENT_TOKEN_TTL_SECS`    | `86400` | default lifetime of an agent token (24 h) |

use std::time::Duration;

use crate::{
    error::{AuthError, Result},
    password::PasswordParams,
    secret::SecretString,
    throttle::ThrottleConfig,
    tokens::MIN_JWT_SECRET_BYTES,
};

#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// HMAC key for access tokens (>= 32 bytes).
    pub jwt_secret: SecretString,
    /// `iss` claim, checked on verification.
    pub issuer: String,
    pub access_ttl: Duration,
    pub refresh_ttl: Duration,
    /// Clock skew tolerated when checking `exp`.
    pub jwt_leeway: Duration,
    /// When true, `verify_bearer` re-reads the user and role from the database
    /// for JWTs, so suspension and role changes take effect immediately instead
    /// of when the access token expires. Costs one query per request.
    pub revalidate_jwt: bool,
    /// Lifetime of an agent token created without an explicit expiry.
    pub agent_token_ttl: Duration,
    pub password: PasswordParams,
    pub throttle: ThrottleConfig,
}

impl AuthConfig {
    pub fn new(jwt_secret: impl Into<SecretString>) -> Self {
        AuthConfig {
            jwt_secret: jwt_secret.into(),
            issuer: "ochna".into(),
            access_ttl: Duration::from_secs(15 * 60),
            refresh_ttl: Duration::from_secs(30 * 24 * 3600),
            jwt_leeway: Duration::ZERO,
            revalidate_jwt: false,
            agent_token_ttl: Duration::from_secs(24 * 3600),
            password: PasswordParams::default(),
            throttle: ThrottleConfig::default(),
        }
    }

    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let secret = get("OCHNA_JWT_SECRET")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AuthError::Config("OCHNA_JWT_SECRET is required".into()))?;
        if secret.len() < MIN_JWT_SECRET_BYTES {
            return Err(AuthError::Config(format!(
                "OCHNA_JWT_SECRET must be at least {MIN_JWT_SECRET_BYTES} bytes"
            )));
        }
        let mut cfg = AuthConfig::new(secret);
        if let Some(v) = get("OCHNA_ACCESS_TOKEN_TTL_SECS") {
            cfg.access_ttl = Duration::from_secs(num("OCHNA_ACCESS_TOKEN_TTL_SECS", &v)?);
        }
        if let Some(v) = get("OCHNA_REFRESH_TOKEN_TTL_SECS") {
            cfg.refresh_ttl = Duration::from_secs(num("OCHNA_REFRESH_TOKEN_TTL_SECS", &v)?);
        }
        if let Some(v) = get("OCHNA_LOGIN_MAX_FAILURES") {
            cfg.throttle.free_failures = num("OCHNA_LOGIN_MAX_FAILURES", &v)?;
        }
        if let Some(v) = get("OCHNA_LOGIN_BASE_DELAY_SECS") {
            cfg.throttle.base_delay = Duration::from_secs(num("OCHNA_LOGIN_BASE_DELAY_SECS", &v)?);
        }
        if let Some(v) = get("OCHNA_LOGIN_MAX_DELAY_SECS") {
            cfg.throttle.max_delay = Duration::from_secs(num("OCHNA_LOGIN_MAX_DELAY_SECS", &v)?);
        }
        if let Some(v) = get("OCHNA_JWT_REVALIDATE") {
            cfg.revalidate_jwt = matches!(v.trim(), "1" | "true" | "TRUE" | "yes");
        }
        if let Some(v) = get("OCHNA_AGENT_TOKEN_TTL_SECS") {
            cfg.agent_token_ttl = Duration::from_secs(num("OCHNA_AGENT_TOKEN_TTL_SECS", &v)?);
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.jwt_secret.len() < MIN_JWT_SECRET_BYTES {
            return Err(AuthError::Config(format!(
                "JWT secret must be at least {MIN_JWT_SECRET_BYTES} bytes"
            )));
        }
        if self.access_ttl.is_zero() || self.refresh_ttl.is_zero() || self.agent_token_ttl.is_zero()
        {
            return Err(AuthError::Config("token lifetimes must be > 0".into()));
        }
        if self.issuer.is_empty() {
            return Err(AuthError::Config("issuer must not be empty".into()));
        }
        Ok(())
    }
}

fn num<T: std::str::FromStr>(name: &str, raw: &str) -> Result<T> {
    raw.trim()
        .parse()
        .map_err(|_| AuthError::Config(format!("{name} must be a number, got '{raw}'")))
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

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn secret_required_and_min_length() {
        assert!(AuthConfig::from_lookup(lookup(&[])).is_err());
        assert!(AuthConfig::from_lookup(lookup(&[("OCHNA_JWT_SECRET", "short")])).is_err());
        assert!(AuthConfig::from_lookup(lookup(&[("OCHNA_JWT_SECRET", SECRET)])).is_ok());
    }

    #[test]
    fn defaults_and_overrides() {
        let c = AuthConfig::from_lookup(lookup(&[("OCHNA_JWT_SECRET", SECRET)])).unwrap();
        assert_eq!(c.access_ttl, Duration::from_secs(900));
        assert_eq!(c.throttle.free_failures, 5);
        assert_eq!(c.agent_token_ttl, Duration::from_secs(86400));
        let c = AuthConfig::from_lookup(lookup(&[
            ("OCHNA_JWT_SECRET", SECRET),
            ("OCHNA_ACCESS_TOKEN_TTL_SECS", "60"),
            ("OCHNA_LOGIN_MAX_FAILURES", "3"),
            ("OCHNA_JWT_REVALIDATE", "true"),
            ("OCHNA_AGENT_TOKEN_TTL_SECS", "3600"),
        ]))
        .unwrap();
        assert_eq!(c.agent_token_ttl, Duration::from_secs(3600));
        assert_eq!(c.access_ttl, Duration::from_secs(60));
        assert_eq!(c.throttle.free_failures, 3);
        assert!(c.revalidate_jwt);
        assert!(
            AuthConfig::from_lookup(lookup(&[
                ("OCHNA_JWT_SECRET", SECRET),
                ("OCHNA_ACCESS_TOKEN_TTL_SECS", "abc")
            ]))
            .is_err()
        );
    }

    #[test]
    fn agent_token_ttl_must_be_positive() {
        assert!(
            AuthConfig::from_lookup(lookup(&[
                ("OCHNA_JWT_SECRET", SECRET),
                ("OCHNA_AGENT_TOKEN_TTL_SECS", "0")
            ]))
            .is_err()
        );
    }

    #[test]
    fn debug_does_not_print_the_secret() {
        let c = AuthConfig::new(SECRET);
        assert!(!format!("{c:?}").contains(SECRET));
    }
}
