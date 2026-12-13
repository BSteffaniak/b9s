//! Exponential backoff with jitter, and the randomness it needs (from the standard library's
//! per-process random hasher keys; nothing here is security-sensitive).

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher as _, Hasher as _},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// A random number in `[0, 1)`.
#[must_use]
pub fn random_unit() -> f64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    // The top 53 bits as a fraction: exactly representable.
    #[allow(clippy::cast_precision_loss)] // 53 bits fit an f64's mantissa
    let unit = (hasher.finish() >> 11) as f64 / (1_u64 << 53) as f64;
    unit
}

/// Delays between retries, doubling from `initial` up to `max`.
///
/// Each is drawn from the upper half of its step (`[d/2, d]`, "equal jitter") so many
/// clients do not retry in lockstep. Once the operation has been healthy for `reset_after`, the next failure starts over.
#[derive(Debug, Clone)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    reset_after: Duration,
    attempt: u32,
    healthy_since: Option<Instant>,
}

impl Default for Backoff {
    /// 0.5 s doubling to 30 s, reset after a healthy minute.
    fn default() -> Self {
        Self::new(
            Duration::from_millis(500),
            Duration::from_secs(30),
            Duration::from_secs(60),
        )
    }
}

impl Backoff {
    /// A backoff from `initial` to `max`, reset after `reset_after` of health.
    #[must_use]
    pub const fn new(initial: Duration, max: Duration, reset_after: Duration) -> Self {
        Self {
            initial,
            max,
            reset_after,
            attempt: 0,
            healthy_since: None,
        }
    }

    /// Failures since the last reset.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The operation is working as of `now`; the clock for the reset starts at the first
    /// such call after a failure.
    pub fn healthy(&mut self, now: Instant) {
        self.healthy_since.get_or_insert(now);
    }

    /// Start over.
    pub const fn reset(&mut self) {
        self.attempt = 0;
        self.healthy_since = None;
    }

    /// The delay before retrying a failure at `now`, with fresh jitter.
    pub fn failure(&mut self, now: Instant) -> Duration {
        self.failure_with(now, random_unit())
    }

    /// The delay before retrying a failure at `now`, with `jitter` in `[0, 1)`: 0 gives
    /// half the step, 1 the whole.
    pub fn failure_with(&mut self, now: Instant, jitter: f64) -> Duration {
        if self
            .healthy_since
            .take()
            .is_some_and(|since| now.saturating_duration_since(since) >= self.reset_after)
        {
            self.attempt = 0;
        }
        let step = self
            .initial
            .saturating_mul(1_u32 << self.attempt.min(20))
            .min(self.max);
        self.attempt = self.attempt.saturating_add(1);
        step.mul_f64(jitter.clamp(0.0, 1.0).mul_add(0.5, 0.5))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_to_the_cap() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        let delays: Vec<_> = (0..9)
            .map(|_| backoff.failure_with(now, 1.0).as_millis())
            .collect();
        assert_eq!(
            delays,
            [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]
        );
        assert_eq!(backoff.attempt(), 9);
        // Far past any shift width, still the cap.
        for _ in 0..100 {
            backoff.failure_with(now, 1.0);
        }
        assert_eq!(backoff.failure_with(now, 1.0), Duration::from_secs(30));
    }

    #[test]
    fn jitter_is_the_upper_half() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        assert_eq!(backoff.failure_with(now, 0.0), Duration::from_millis(250));
        assert_eq!(backoff.failure_with(now, 0.5), Duration::from_millis(750));
        for _ in 0..1000 {
            let mut fresh = Backoff::default();
            let delay = fresh.failure(now);
            assert!(
                delay >= Duration::from_millis(250) && delay <= Duration::from_millis(500),
                "{delay:?}"
            );
        }
    }

    #[test]
    fn resets_after_a_healthy_minute() {
        let mut backoff = Backoff::default();
        let start = Instant::now();
        for _ in 0..4 {
            backoff.failure_with(start, 1.0);
        }
        // Healthy, but only briefly: keeps climbing.
        backoff.healthy(start);
        assert_eq!(
            backoff.failure_with(start + Duration::from_secs(10), 1.0),
            Duration::from_secs(8)
        );
        // Healthy for a minute: starts over.
        backoff.healthy(start + Duration::from_secs(20));
        backoff.healthy(start + Duration::from_secs(50)); // the first call counts
        assert_eq!(
            backoff.failure_with(start + Duration::from_secs(80), 1.0),
            Duration::from_millis(500)
        );
        assert_eq!(backoff.attempt(), 1);
        backoff.reset();
        assert_eq!(backoff.attempt(), 0);
    }

    #[test]
    fn random_units() {
        let values: Vec<f64> = (0..1000).map(|_| random_unit()).collect();
        assert!(values.iter().all(|v| (0.0..1.0).contains(v)));
        let mean = values.iter().sum::<f64>() / 1000.0;
        assert!((0.4..0.6).contains(&mean), "{mean}");
    }
}
