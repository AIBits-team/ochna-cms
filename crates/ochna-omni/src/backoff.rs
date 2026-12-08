//! Retry delays. Pure functions so the policy is unit tested.

use std::time::Duration;

/// Longest a platform's `Retry-After` is honoured (a day-long ban is a
/// problem for a person, not something to wait out silently).
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(6 * 3600);
/// Delay after a rate limit answer that carries no hint.
pub const DEFAULT_RATE_LIMIT_DELAY: Duration = Duration::from_secs(60);

/// Exponential backoff with full-range jitter of +-20 %:
/// `base * 2^(attempt-1)` capped at `cap`, `attempt` counting from 1.
/// `unit` is a random number in `[0, 1)` (injected for tests).
pub fn retry_delay(attempt: i32, base: Duration, cap: Duration, unit: f64) -> Duration {
    let exp = (attempt.max(1) - 1).min(30) as u32;
    let raw = base.as_secs_f64() * 2f64.powi(exp as i32);
    let capped = raw.min(cap.as_secs_f64());
    let jitter = 0.8 + 0.4 * unit.clamp(0.0, 1.0);
    Duration::from_secs_f64((capped * jitter).max(0.001))
}

/// The delay for a rate limited answer: the platform's hint, clamped.
pub fn rate_limit_delay(hint: Option<Duration>) -> Duration {
    hint.unwrap_or(DEFAULT_RATE_LIMIT_DELAY)
        .clamp(Duration::from_secs(1), MAX_RETRY_AFTER)
}

/// A random number in `[0, 1)`.
pub fn random_unit() -> f64 {
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() {
        return 0.5;
    }
    (u64::from_le_bytes(b) >> 11) as f64 / (1u64 << 53) as f64
}

/// Seconds a token bucket needs to hold one token again.
pub fn bucket_wait(tokens: f64, rate_per_minute: i32) -> Duration {
    let missing = (1.0 - tokens).max(0.0);
    Duration::from_secs_f64(missing * 60.0 / f64::from(rate_per_minute.max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn doubles_until_the_cap() {
        let d = |a| retry_delay(a, S(30), S(3600), 0.5).as_secs_f64();
        assert_eq!(d(1), 30.0);
        assert_eq!(d(2), 60.0);
        assert_eq!(d(3), 120.0);
        assert_eq!(d(8), 3600.0);
        assert_eq!(d(60), 3600.0);
        assert_eq!(d(0), 30.0);
    }

    #[test]
    fn jitter_stays_within_twenty_percent() {
        let lo = retry_delay(3, S(10), S(1000), 0.0).as_secs_f64();
        let hi = retry_delay(3, S(10), S(1000), 0.999_999).as_secs_f64();
        assert!((lo - 32.0).abs() < 1e-6);
        assert!(hi > 47.9 && hi <= 48.0);
    }

    #[test]
    fn rate_limit_hint_is_clamped() {
        assert_eq!(rate_limit_delay(None), DEFAULT_RATE_LIMIT_DELAY);
        assert_eq!(rate_limit_delay(Some(S(0))), S(1));
        assert_eq!(rate_limit_delay(Some(S(10))), S(10));
        assert_eq!(rate_limit_delay(Some(S(10_000_000))), MAX_RETRY_AFTER);
    }

    #[test]
    fn bucket_wait_matches_the_rate() {
        assert_eq!(bucket_wait(0.0, 60), S(1));
        assert_eq!(bucket_wait(0.5, 30), S(1));
        assert_eq!(bucket_wait(1.5, 30), Duration::ZERO);
    }

    #[test]
    fn random_unit_is_in_range() {
        for _ in 0..100 {
            let u = random_unit();
            assert!((0.0..1.0).contains(&u));
        }
    }
}
