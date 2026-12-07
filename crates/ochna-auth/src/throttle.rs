//! Failed-login throttling.
//!
//! [`LoginLimiter`] is the hook the service calls; [`MemoryLoginThrottle`] is a
//! per-process implementation keyed by (email, ip). After `free_failures`
//! failures the key is locked out for `base_delay * 2^(failures - free_failures)`
//! (capped at `max_delay`), doubling with every further failure. A success
//! clears the key; keys that have been quiet for `reset_after` are forgotten.
//!
//! In-memory means a limit per node, not per cluster. Replace it with a shared
//! implementation of the trait if a strict global limit is required.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Hook used by the service around login attempts.
pub trait LoginLimiter: Send + Sync {
    /// `Err(retry_after)` when the attempt must be refused without even
    /// looking at the credentials.
    fn check(&self, email: &str, ip: Option<&str>) -> Result<(), Duration>;
    fn record_failure(&self, email: &str, ip: Option<&str>);
    fn record_success(&self, email: &str, ip: Option<&str>);
}

#[derive(Debug, Clone)]
pub struct ThrottleConfig {
    /// Failures allowed before the first lockout.
    pub free_failures: u32,
    /// Lockout after the first over-limit failure; doubles each time.
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// Forget a key this long after its last failure.
    pub reset_after: Duration,
    /// Upper bound on tracked keys (memory bound against key flooding).
    pub max_entries: usize,
}

impl Default for ThrottleConfig {
    fn default() -> Self {
        ThrottleConfig {
            free_failures: 5,
            base_delay: Duration::from_secs(5),
            max_delay: Duration::from_secs(15 * 60),
            reset_after: Duration::from_secs(30 * 60),
            max_entries: 100_000,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    last_failure: Instant,
    locked_until: Option<Instant>,
}

#[derive(Debug)]
pub struct MemoryLoginThrottle {
    cfg: ThrottleConfig,
    entries: Mutex<HashMap<(String, String), Entry>>,
}

impl MemoryLoginThrottle {
    pub fn new(cfg: ThrottleConfig) -> Self {
        MemoryLoginThrottle {
            cfg,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn key(email: &str, ip: Option<&str>) -> (String, String) {
        (email.trim().to_lowercase(), ip.unwrap_or("").to_string())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Entry>> {
        // A poisoned lock only means a panic elsewhere; the map is still usable.
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Time injected variant of [`LoginLimiter::check`].
    pub fn check_at(&self, email: &str, ip: Option<&str>, now: Instant) -> Result<(), Duration> {
        let map = self.lock();
        match map.get(&Self::key(email, ip)) {
            Some(e) => match e.locked_until {
                Some(until) if until > now => Err(until - now),
                _ => Ok(()),
            },
            None => Ok(()),
        }
    }

    /// Time injected variant of [`LoginLimiter::record_failure`].
    pub fn record_failure_at(&self, email: &str, ip: Option<&str>, now: Instant) {
        let mut map = self.lock();
        let key = Self::key(email, ip);
        if !map.contains_key(&key) && map.len() >= self.cfg.max_entries {
            Self::evict(&mut map, &self.cfg, now);
        }
        let entry = map.entry(key).or_insert(Entry {
            failures: 0,
            last_failure: now,
            locked_until: None,
        });
        // A long quiet period forgives old failures.
        if now.saturating_duration_since(entry.last_failure) > self.cfg.reset_after {
            entry.failures = 0;
            entry.locked_until = None;
        }
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure = now;
        if entry.failures > self.cfg.free_failures {
            let over = entry.failures - self.cfg.free_failures - 1;
            let factor = 1u32.checked_shl(over.min(30)).unwrap_or(u32::MAX);
            let delay = self
                .cfg
                .base_delay
                .checked_mul(factor)
                .unwrap_or(self.cfg.max_delay)
                .min(self.cfg.max_delay);
            entry.locked_until = Some(now + delay);
        }
    }

    pub fn record_success_at(&self, email: &str, ip: Option<&str>) {
        self.lock().remove(&Self::key(email, ip));
    }

    fn evict(map: &mut HashMap<(String, String), Entry>, cfg: &ThrottleConfig, now: Instant) {
        // Drop quiet entries first; if that is not enough, drop the oldest tenth.
        map.retain(|_, e| now.saturating_duration_since(e.last_failure) <= cfg.reset_after);
        if map.len() >= cfg.max_entries {
            let mut by_age: Vec<_> = map
                .iter()
                .map(|(k, e)| (e.last_failure, k.clone()))
                .collect();
            by_age.sort();
            for (_, k) in by_age.into_iter().take((cfg.max_entries / 10).max(1)) {
                map.remove(&k);
            }
        }
    }
}

impl LoginLimiter for MemoryLoginThrottle {
    fn check(&self, email: &str, ip: Option<&str>) -> Result<(), Duration> {
        self.check_at(email, ip, Instant::now())
    }
    fn record_failure(&self, email: &str, ip: Option<&str>) {
        self.record_failure_at(email, ip, Instant::now())
    }
    fn record_success(&self, email: &str, ip: Option<&str>) {
        self.record_success_at(email, ip)
    }
}

/// A limiter that never limits (for tests and deployments with an external limiter).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoLimit;

impl LoginLimiter for NoLimit {
    fn check(&self, _: &str, _: Option<&str>) -> Result<(), Duration> {
        Ok(())
    }
    fn record_failure(&self, _: &str, _: Option<&str>) {}
    fn record_success(&self, _: &str, _: Option<&str>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ThrottleConfig {
        ThrottleConfig {
            free_failures: 5,
            base_delay: Duration::from_secs(2),
            max_delay: Duration::from_secs(60),
            reset_after: Duration::from_secs(600),
            max_entries: 100,
        }
    }

    #[test]
    fn five_free_failures_then_backoff() {
        let t = MemoryLoginThrottle::new(cfg());
        let t0 = Instant::now();
        for _ in 0..5 {
            assert!(t.check_at("a@b.co", Some("1.1.1.1"), t0).is_ok());
            t.record_failure_at("a@b.co", Some("1.1.1.1"), t0);
        }
        // 5 failures: still allowed (5 free), the 6th failure locks.
        assert!(t.check_at("a@b.co", Some("1.1.1.1"), t0).is_ok());
        t.record_failure_at("a@b.co", Some("1.1.1.1"), t0);
        let wait = t.check_at("a@b.co", Some("1.1.1.1"), t0).unwrap_err();
        assert_eq!(wait, Duration::from_secs(2));
        // locked until the delay passes
        assert!(
            t.check_at("a@b.co", Some("1.1.1.1"), t0 + Duration::from_millis(1999))
                .is_err()
        );
        assert!(
            t.check_at("a@b.co", Some("1.1.1.1"), t0 + Duration::from_secs(2))
                .is_ok()
        );
    }

    #[test]
    fn delay_doubles_and_is_capped() {
        let t = MemoryLoginThrottle::new(cfg());
        let mut now = Instant::now();
        let mut delays = vec![];
        for i in 0..14 {
            t.record_failure_at("a@b.co", None, now);
            if i >= 5 {
                let d = t.check_at("a@b.co", None, now).unwrap_err();
                delays.push(d.as_secs());
                now += d; // wait it out, then fail again
            }
        }
        assert_eq!(&delays[..5], &[2, 4, 8, 16, 32]);
        assert!(delays[5..].iter().all(|d| *d == 60), "{delays:?}");
    }

    #[test]
    fn keys_are_per_email_and_ip() {
        let t = MemoryLoginThrottle::new(cfg());
        let now = Instant::now();
        for _ in 0..6 {
            t.record_failure_at("a@b.co", Some("1.1.1.1"), now);
        }
        assert!(t.check_at("a@b.co", Some("1.1.1.1"), now).is_err());
        assert!(t.check_at("a@b.co", Some("2.2.2.2"), now).is_ok());
        assert!(t.check_at("c@d.co", Some("1.1.1.1"), now).is_ok());
        // email case does not create a bypass
        assert!(t.check_at("A@B.CO", Some("1.1.1.1"), now).is_err());
    }

    #[test]
    fn success_clears_state() {
        let t = MemoryLoginThrottle::new(cfg());
        let now = Instant::now();
        for _ in 0..6 {
            t.record_failure_at("a@b.co", None, now);
        }
        assert!(t.check_at("a@b.co", None, now).is_err());
        t.record_success_at("a@b.co", None);
        assert!(t.check_at("a@b.co", None, now).is_ok());
        assert!(t.is_empty());
    }

    #[test]
    fn quiet_period_forgives_failures() {
        let t = MemoryLoginThrottle::new(cfg());
        let t0 = Instant::now();
        for _ in 0..6 {
            t.record_failure_at("a@b.co", None, t0);
        }
        let later = t0 + Duration::from_secs(601);
        assert!(t.check_at("a@b.co", None, later).is_ok());
        // a fresh failure starts counting from zero again
        t.record_failure_at("a@b.co", None, later);
        assert!(t.check_at("a@b.co", None, later).is_ok());
    }

    #[test]
    fn memory_is_bounded() {
        let mut c = cfg();
        c.max_entries = 50;
        let t = MemoryLoginThrottle::new(c);
        let now = Instant::now();
        for i in 0..500 {
            t.record_failure_at(&format!("u{i}@x.io"), None, now + Duration::from_millis(i));
        }
        assert!(t.len() <= 50, "len = {}", t.len());
    }

    #[test]
    fn trait_object_works_with_real_clock() {
        let t: Box<dyn LoginLimiter> = Box::new(MemoryLoginThrottle::new(cfg()));
        for _ in 0..6 {
            t.record_failure("x@y.zz", None);
        }
        assert!(t.check("x@y.zz", None).is_err());
        t.record_success("x@y.zz", None);
        assert!(t.check("x@y.zz", None).is_ok());
    }
}
