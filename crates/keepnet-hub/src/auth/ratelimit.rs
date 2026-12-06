//! In-memory login throttling.
//!
//! Failures are counted per key (client IP and, separately, username). The
//! first [`FREE_FAILURES`] failures inside a [`WINDOW`] of inactivity are
//! free. After that each attempt must wait `min(1 s * 2^(failures - 3), 60 s)`
//! since the last failure; attempts that come sooner are refused without
//! checking the password. A success clears the counters.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const FREE_FAILURES: u32 = 3;
pub const WINDOW: Duration = Duration::from_secs(15 * 60);
pub const MAX_WAIT: Duration = Duration::from_secs(60);

struct Entry {
    failures: u32,
    last_failure: Instant,
}

#[derive(Default)]
pub struct RateLimiter {
    entries: Mutex<HashMap<String, Entry>>,
}

/// How long to wait after the `failures`-th failure.
pub fn required_wait(failures: u32) -> Duration {
    if failures < FREE_FAILURES {
        return Duration::ZERO;
    }
    let exp = (failures - FREE_FAILURES).min(10);
    Duration::from_secs(1u64 << exp).min(MAX_WAIT)
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// `Err(wait)` when an attempt for any of `keys` must be refused now.
    pub fn check(&self, keys: &[&str]) -> Result<(), Duration> {
        self.check_at(keys, Instant::now())
    }

    pub fn check_at(&self, keys: &[&str], now: Instant) -> Result<(), Duration> {
        let map = self.entries.lock().expect("rate limiter poisoned");
        let mut worst = Duration::ZERO;
        for key in keys {
            let Some(e) = map.get(*key) else { continue };
            let since = now.saturating_duration_since(e.last_failure);
            if since >= WINDOW {
                continue;
            }
            let wait = required_wait(e.failures);
            if since < wait {
                worst = worst.max(wait - since);
            }
        }
        if worst.is_zero() { Ok(()) } else { Err(worst) }
    }

    /// Checks and, when the attempt is allowed, immediately counts it as a
    /// failure under the same lock. A burst of parallel attempts therefore
    /// cannot all slip through the check before any failure is recorded.
    /// Call [`RateLimiter::reset`] when the attempt turns out to be a success.
    pub fn reserve(&self, keys: &[&str]) -> Result<(), Duration> {
        self.reserve_at(keys, Instant::now())
    }

    pub fn reserve_at(&self, keys: &[&str], now: Instant) -> Result<(), Duration> {
        let mut map = self.entries.lock().expect("rate limiter poisoned");
        let mut worst = Duration::ZERO;
        for key in keys {
            let Some(e) = map.get(*key) else { continue };
            let since = now.saturating_duration_since(e.last_failure);
            if since >= WINDOW {
                continue;
            }
            let wait = required_wait(e.failures);
            if since < wait {
                worst = worst.max(wait - since);
            }
        }
        if !worst.is_zero() {
            return Err(worst);
        }
        Self::record_locked(&mut map, keys, now);
        Ok(())
    }

    pub fn record_failure(&self, keys: &[&str]) {
        self.record_failure_at(keys, Instant::now());
    }

    pub fn record_failure_at(&self, keys: &[&str], now: Instant) {
        let mut map = self.entries.lock().expect("rate limiter poisoned");
        Self::record_locked(&mut map, keys, now);
    }

    fn record_locked(map: &mut HashMap<String, Entry>, keys: &[&str], now: Instant) {
        if map.len() > 10_000 {
            map.retain(|_, e| now.saturating_duration_since(e.last_failure) < WINDOW);
        }
        for key in keys {
            let e = map.entry((*key).to_string()).or_insert(Entry {
                failures: 0,
                last_failure: now,
            });
            if now.saturating_duration_since(e.last_failure) >= WINDOW {
                e.failures = 0;
            }
            e.failures = e.failures.saturating_add(1);
            e.last_failure = now;
        }
    }

    pub fn reset(&self, keys: &[&str]) {
        let mut map = self.entries.lock().expect("rate limiter poisoned");
        for key in keys {
            map.remove(*key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_schedule() {
        assert_eq!(required_wait(0), Duration::ZERO);
        assert_eq!(required_wait(2), Duration::ZERO);
        assert_eq!(required_wait(3), Duration::from_secs(1));
        assert_eq!(required_wait(4), Duration::from_secs(2));
        assert_eq!(required_wait(5), Duration::from_secs(4));
        assert_eq!(required_wait(8), Duration::from_secs(32));
        assert_eq!(required_wait(9), Duration::from_secs(60));
        assert_eq!(required_wait(1000), Duration::from_secs(60));
    }

    #[test]
    fn three_free_then_delays() {
        let rl = RateLimiter::new();
        let t0 = Instant::now();
        let keys = ["ip:1.2.3.4", "user:owner"];
        for i in 0..3 {
            assert!(rl.check_at(&keys, t0).is_ok(), "attempt {i} is free");
            rl.record_failure_at(&keys, t0);
        }
        // Fourth attempt immediately: must wait 1 s.
        let wait = rl.check_at(&keys, t0).unwrap_err();
        assert_eq!(wait, Duration::from_secs(1));
        // Half a second later: 500 ms left.
        let wait = rl
            .check_at(&keys, t0 + Duration::from_millis(500))
            .unwrap_err();
        assert_eq!(wait, Duration::from_millis(500));
        // After the wait the attempt is allowed; failing again doubles it.
        let t1 = t0 + Duration::from_secs(1);
        assert!(rl.check_at(&keys, t1).is_ok());
        rl.record_failure_at(&keys, t1);
        assert_eq!(rl.check_at(&keys, t1).unwrap_err(), Duration::from_secs(2));
    }

    #[test]
    fn reserve_counts_attempts_atomically() {
        let rl = RateLimiter::new();
        let t0 = Instant::now();
        let keys = ["ip:1.2.3.4", "user:owner"];
        // Nothing is ever reset, as with a burst of wrong passwords.
        let allowed = (0..60).filter(|_| rl.reserve_at(&keys, t0).is_ok()).count();
        assert_eq!(allowed, FREE_FAILURES as usize);
        // A success clears the reservation.
        rl.reset(&keys);
        assert!(rl.reserve_at(&keys, t0).is_ok());
    }

    #[test]
    fn keys_are_independent_and_reset_clears() {
        let rl = RateLimiter::new();
        let t0 = Instant::now();
        for _ in 0..3 {
            rl.record_failure_at(&["user:a"], t0);
        }
        assert!(rl.check_at(&["user:a"], t0).is_err());
        assert!(rl.check_at(&["user:b"], t0).is_ok());
        assert!(
            rl.check_at(&["ip:x", "user:a"], t0).is_err(),
            "any key blocks"
        );
        rl.reset(&["user:a"]);
        assert!(rl.check_at(&["user:a"], t0).is_ok());
    }

    #[test]
    fn counters_expire_after_the_window() {
        let rl = RateLimiter::new();
        let t0 = Instant::now();
        for _ in 0..6 {
            rl.record_failure_at(&["k"], t0);
        }
        assert!(rl.check_at(&["k"], t0).is_err());
        let later = t0 + WINDOW + Duration::from_secs(1);
        assert!(rl.check_at(&["k"], later).is_ok());
        rl.record_failure_at(&["k"], later);
        assert!(rl.check_at(&["k"], later).is_ok(), "counter restarted");
    }
}
