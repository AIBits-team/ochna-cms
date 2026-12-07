//! Password policy, argon2id hashing and email normalisation.
//!
//! Hashing is CPU and memory hard, so the async entry points run it on the
//! blocking thread pool, behind a semaphore that bounds how many hashes (and
//! therefore how many `m_cost` memory blocks) can be in flight at once.

use std::sync::Arc;

use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use tokio::sync::Semaphore;

use crate::error::{AuthError, Result};

pub const MIN_PASSWORD_LEN: usize = 10;
pub const MAX_PASSWORD_LEN: usize = 128;
const MAX_EMAIL_LEN: usize = 254;

/// Argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordParams {
    /// Memory in KiB.
    pub m_cost_kib: u32,
    /// Iterations.
    pub t_cost: u32,
    /// Parallelism (lanes).
    pub p_cost: u32,
}

impl Default for PasswordParams {
    /// OWASP password-storage cheat sheet, option "m=46 MiB, t=1, p=1".
    fn default() -> Self {
        PasswordParams {
            m_cost_kib: 47_104,
            t_cost: 1,
            p_cost: 1,
        }
    }
}

impl PasswordParams {
    /// Very cheap parameters for unit tests. NEVER use in production.
    pub fn insecure_fast_for_tests() -> Self {
        PasswordParams {
            m_cost_kib: 64,
            t_cost: 1,
            p_cost: 1,
        }
    }

    fn to_argon_params(self) -> Result<Params> {
        Params::new(self.m_cost_kib, self.t_cost, self.p_cost, None)
            .map_err(|e| AuthError::Config(format!("invalid argon2 parameters: {e}")))
    }
}

/// Lower-case and trim an email, and sanity check its shape.
///
/// This is intentionally not a full RFC 5322 parser: exactly one `@`, a
/// non-empty local part, a domain containing a dot, no whitespace or control
/// characters, at most 254 characters.
pub fn normalize_email(raw: &str) -> Result<String> {
    let email = raw.trim().to_lowercase();
    if email.is_empty() || email.len() > MAX_EMAIL_LEN {
        return Err(AuthError::invalid("email has an invalid length"));
    }
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AuthError::invalid("email contains invalid characters"));
    }
    let mut parts = email.split('@');
    let (local, domain, rest) = (parts.next(), parts.next(), parts.next());
    match (local, domain, rest) {
        (Some(l), Some(d), None)
            if !l.is_empty()
                && l.len() <= 64
                && d.contains('.')
                && !d.starts_with('.')
                && !d.ends_with('.')
                && !d.contains("..") =>
        {
            Ok(email)
        }
        _ => Err(AuthError::invalid("email is not a valid address")),
    }
}

/// Password policy: 10 to 128 characters, not (case-insensitively) equal to
/// the account's email, not blank.
pub fn validate_password(password: &str, email: Option<&str>) -> Result<()> {
    let chars = password.chars().count();
    if chars < MIN_PASSWORD_LEN {
        return Err(AuthError::WeakPassword(format!(
            "must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    if chars > MAX_PASSWORD_LEN {
        return Err(AuthError::WeakPassword(format!(
            "must be at most {MAX_PASSWORD_LEN} characters"
        )));
    }
    if password.trim().is_empty() {
        return Err(AuthError::WeakPassword("must not be blank".into()));
    }
    if let Some(email) = email
        && password.trim().to_lowercase() == email.trim().to_lowercase()
    {
        return Err(AuthError::WeakPassword(
            "must not be the same as the email".into(),
        ));
    }
    Ok(())
}

/// Hash with argon2id, returning a PHC string. Synchronous and CPU heavy.
pub fn hash_password_sync(params: PasswordParams, password: &str) -> Result<String> {
    let argon = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        params.to_argon_params()?,
    );
    let hash = argon
        .hash_password(password.as_bytes())
        .map_err(|e| AuthError::internal(format!("password hashing failed: {e}")))?;
    Ok(hash.to_string())
}

/// Verify against a PHC string; the comparison inside argon2 is constant time.
/// Malformed stored hashes verify as `false`.
pub fn verify_password_sync(password: &str, phc: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// True when `phc` is not an argon2id hash with exactly `params`.
pub fn needs_rehash(params: PasswordParams, phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return true;
    };
    if parsed.algorithm.as_str() != "argon2id" {
        return true;
    }
    match Params::try_from(&parsed) {
        Ok(p) => {
            p.m_cost() != params.m_cost_kib
                || p.t_cost() != params.t_cost
                || p.p_cost() != params.p_cost
        }
        Err(_) => true,
    }
}

/// Async hashing service: parameters, a concurrency bound and a dummy hash
/// used to equalise timing when the account does not exist.
#[derive(Clone)]
pub struct PasswordService {
    params: PasswordParams,
    permits: Arc<Semaphore>,
    dummy_hash: Arc<String>,
}

impl std::fmt::Debug for PasswordService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordService")
            .field("params", &self.params)
            .finish_non_exhaustive()
    }
}

impl PasswordService {
    /// Create the service. Computes one hash eagerly (the dummy hash).
    pub fn new(params: PasswordParams) -> Result<Self> {
        let permits = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .max(2);
        // The dummy password is random per process and never matches anything
        // a client can know in advance.
        let mut seed = [0u8; 16];
        getrandom::fill(&mut seed)
            .map_err(|e| AuthError::internal(format!("random source failed: {e}")))?;
        let dummy = hash_password_sync(params, &format!("dummy-{seed:?}"))?;
        Ok(PasswordService {
            params,
            permits: Arc::new(Semaphore::new(permits)),
            dummy_hash: Arc::new(dummy),
        })
    }

    pub fn params(&self) -> PasswordParams {
        self.params
    }

    pub async fn hash(&self, password: &str) -> Result<String> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| AuthError::internal("hash semaphore closed"))?;
        let (params, pw) = (self.params, password.to_string());
        tokio::task::spawn_blocking(move || hash_password_sync(params, &pw))
            .await
            .map_err(|e| AuthError::internal(format!("hash task failed: {e}")))?
    }

    pub async fn verify(&self, password: &str, phc: &str) -> bool {
        let Ok(_permit) = self.permits.acquire().await else {
            return false;
        };
        let (pw, phc) = (password.to_string(), phc.to_string());
        tokio::task::spawn_blocking(move || verify_password_sync(&pw, &phc))
            .await
            .unwrap_or(false)
    }

    /// Burn the same time as a real verification and always return `false`.
    /// Call this when the account does not exist (or has no password).
    pub async fn verify_dummy(&self, password: &str) -> bool {
        let dummy = Arc::clone(&self.dummy_hash);
        let _ = self.verify(password, &dummy).await;
        false
    }

    pub fn needs_rehash(&self, phc: &str) -> bool {
        needs_rehash(self.params, phc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fast() -> PasswordParams {
        PasswordParams::insecure_fast_for_tests()
    }

    #[test]
    fn policy_length_bounds() {
        assert!(matches!(
            validate_password("short", None),
            Err(AuthError::WeakPassword(_))
        ));
        assert!(validate_password(&"a".repeat(9), None).is_err());
        assert!(validate_password(&"a".repeat(10), None).is_ok());
        assert!(validate_password(&"a".repeat(128), None).is_ok());
        assert!(validate_password(&"a".repeat(129), None).is_err());
        // counted in characters, not bytes
        assert!(validate_password(&"é".repeat(10), None).is_ok());
        assert!(validate_password(&"é".repeat(128), None).is_ok());
    }

    #[test]
    fn policy_rejects_blank_and_email_equal() {
        assert!(validate_password("          ", None).is_err());
        assert!(validate_password("alice@example.com", Some("alice@example.com")).is_err());
        assert!(validate_password("Alice@Example.com", Some("alice@example.com")).is_err());
        assert!(validate_password("alice@example.com", Some("bob@example.com")).is_ok());
    }

    #[test]
    fn hash_round_trip_and_phc_format() {
        let h = hash_password_sync(fast(), "correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$v=19$m=64,t=1,p=1$"), "{h}");
        assert!(verify_password_sync("correct horse battery", &h));
        assert!(!verify_password_sync("correct horse batterz", &h));
        assert!(!verify_password_sync("", &h));
    }

    #[test]
    fn salts_are_unique() {
        let a = hash_password_sync(fast(), "same password!").unwrap();
        let b = hash_password_sync(fast(), "same password!").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn malformed_hash_never_verifies() {
        assert!(!verify_password_sync("whatever-pass", ""));
        assert!(!verify_password_sync("whatever-pass", "not a phc string"));
        assert!(!verify_password_sync("whatever-pass", "$argon2id$garbage"));
    }

    #[test]
    fn rehash_detection() {
        let h = hash_password_sync(fast(), "correct horse battery").unwrap();
        assert!(!needs_rehash(fast(), &h));
        let stronger = PasswordParams {
            m_cost_kib: 128,
            ..fast()
        };
        assert!(needs_rehash(stronger, &h));
        assert!(needs_rehash(fast(), "garbage"));
    }

    #[test]
    fn bad_params_are_config_errors() {
        let bad = PasswordParams {
            m_cost_kib: 1,
            t_cost: 1,
            p_cost: 1,
        };
        assert!(matches!(
            hash_password_sync(bad, "whatever-pass"),
            Err(AuthError::Config(_))
        ));
    }

    #[test]
    fn email_normalisation() {
        assert_eq!(
            normalize_email("  Alice@Example.COM ").unwrap(),
            "alice@example.com"
        );
        for bad in [
            "",
            "alice",
            "alice@",
            "@example.com",
            "a@b",
            "a@@b.com",
            "a b@c.com",
            "a@b..com",
            "a@.com",
            "a@b.com.",
            "a\n@b.com",
        ] {
            assert!(normalize_email(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(normalize_email(&format!("{}@x.io", "a".repeat(300))).is_err());
    }

    #[tokio::test]
    async fn service_hash_verify_and_dummy() {
        let svc = PasswordService::new(fast()).unwrap();
        let h = svc.hash("a long enough password").await.unwrap();
        assert!(svc.verify("a long enough password", &h).await);
        assert!(!svc.verify("another long password", &h).await);
        assert!(!svc.verify_dummy("a long enough password").await);
        assert!(!svc.needs_rehash(&h));
    }
}
