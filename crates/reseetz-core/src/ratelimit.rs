//! Token-bucket rate limiter driven by a [`Clock`](crate::clock::Clock).

use crate::clock::{SharedClock, lock};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Bucket {
    rate_per_sec: f64,
    burst: f64,
    clock: SharedClock,
    state: Mutex<(f64, Instant)>,
}

impl Bucket {
    /// Refills `rate_per_sec` tokens per second up to `burst`; starts full.
    /// A negative or NaN rate never refills (it used to drain the bucket below zero).
    pub fn new(rate_per_sec: f64, burst: u32, clock: SharedClock) -> Self {
        let rate_per_sec = if rate_per_sec > 0.0 { rate_per_sec } else { 0.0 };
        let now = clock.now();
        Bucket { rate_per_sec, burst: f64::from(burst), clock, state: Mutex::new((f64::from(burst), now)) }
    }

    fn refill(&self, s: &mut (f64, Instant)) {
        let now = self.clock.now();
        let elapsed = now.saturating_duration_since(s.1).as_secs_f64();
        // No time, no tokens: an infinite rate times zero elapsed would be NaN.
        if elapsed > 0.0 {
            s.0 = (s.0 + elapsed * self.rate_per_sec).min(self.burst);
        }
        s.1 = now;
    }

    pub fn allow(&self) -> bool {
        self.allow_n(1)
    }

    /// Takes `n` tokens if available.
    pub fn allow_n(&self, n: u32) -> bool {
        let mut s = lock(&self.state);
        self.refill(&mut s);
        if s.0 >= f64::from(n) {
            s.0 -= f64::from(n);
            true
        } else {
            false
        }
    }

    /// How long until `n` tokens are available: zero if now, `Duration::MAX` if never (more than
    /// `burst`, a bucket that doesn't refill, or longer than a `Duration` holds). Callers sleep
    /// this long and retry.
    pub fn wait_time(&self, n: u32) -> Duration {
        let mut s = lock(&self.state);
        self.refill(&mut s);
        let missing = f64::from(n) - s.0;
        if missing <= 0.0 {
            return Duration::ZERO;
        }
        // The bucket never holds more than `burst`, and a zero rate never refills: either way a
        // finite answer would have the caller retry forever, a zero one in a busy loop.
        if f64::from(n) > self.burst || self.rate_per_sec <= 0.0 {
            return Duration::MAX;
        }
        // At least a nanosecond: a huge rate's wait would otherwise round to "now".
        Duration::try_from_secs_f64(missing / self.rate_per_sec).unwrap_or(Duration::MAX).max(Duration::from_nanos(1))
    }

    pub fn available(&self) -> f64 {
        let mut s = lock(&self.state);
        self.refill(&mut s);
        s.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Fake;
    use std::sync::Arc;

    #[test]
    fn bursts_then_refills_with_time() {
        let clock = Fake::default();
        let b = Bucket::new(10.0, 3, Arc::new(clock.clone()));
        assert!(b.allow() && b.allow() && b.allow());
        assert!(!b.allow());
        assert_eq!(b.wait_time(1), Duration::from_millis(100));
        clock.advance(Duration::from_millis(100));
        assert!(b.allow());
        clock.advance(Duration::from_secs(60));
        assert!((b.available() - 3.0).abs() < 1e-9, "capped at burst");
        assert!(!b.allow_n(4));
    }

    #[test]
    fn wait_time_never_panics_on_extreme_rates() {
        for rate in [f64::MIN_POSITIVE, f64::NAN, 0.0, -1.0, f64::INFINITY] {
            let b = Bucket::new(rate, 1, Arc::new(Fake::default()));
            assert!(b.allow());
            let _ = b.wait_time(u32::MAX);
        }
        let b = Bucket::new(f64::MIN_POSITIVE, 0, Arc::new(Fake::default()));
        assert_eq!(b.wait_time(1), Duration::MAX);
        let b = Bucket::new(f64::NAN, 0, Arc::new(Fake::default()));
        assert_eq!(b.wait_time(1), Duration::MAX);
    }

    /// Found in review: a bucket whose rate was clamped to zero never refills, but `wait_time`
    /// said "now", so a sleep-and-retry caller spun.
    #[test]
    fn a_bucket_that_never_refills_waits_forever() {
        for rate in [0.0, -1.0, f64::NAN] {
            let b = Bucket::new(rate, 1, Arc::new(Fake::default()));
            assert_eq!(b.wait_time(1), Duration::ZERO, "the burst is there");
            assert!(b.allow());
            assert_eq!(b.wait_time(1), Duration::MAX, "rate {rate}");
            assert_eq!(b.wait_time(0), Duration::ZERO);
        }
    }

    /// Found by the model test: more tokens than the burst can never be available, but the wait
    /// was finite (and at a huge rate rounded to zero).
    #[test]
    fn more_than_the_burst_waits_forever() {
        let b = Bucket::new(1e300, 0, Arc::new(Fake::default()));
        assert_eq!(b.wait_time(1), Duration::MAX);
        let b = Bucket::new(10.0, 3, Arc::new(Fake::default()));
        assert_eq!(b.wait_time(4), Duration::MAX);
        assert!(b.allow_n(3));
        assert_eq!(b.wait_time(1), Duration::from_millis(100));
        assert_eq!(b.wait_time(3), Duration::from_millis(300), "exactly the burst does come back");
    }

    /// Model test (tear-pbt): any sequence of takes and clock jumps, at any rate and burst,
    /// including the extremes. `available()` stays in `[0, burst]`, a take succeeds exactly when
    /// that many tokens are available, and `wait_time` never panics. A failure prints a
    /// `PBT_REPLAY=tpbt2_...` line that replays it.
    mod model {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        #[derive(Clone, Debug)]
        enum Act {
            Take(u32),
            Wait(u32),
            AdvanceMs(u64),
        }

        #[test]
        fn tokens_stay_within_zero_and_burst() {
            let rate = gens::one_of(vec![
                gens::f64_range(0.0..=1_000.0),
                gens::constant(f64::MIN_POSITIVE),
                gens::constant(1e300),
                gens::constant(f64::NAN),
                gens::constant(-1.0),
            ]);
            let act = gens::frequency([
                (4, gens::u32_range(0..=12).map(Act::Take)),
                (1, gens::u32_range(0..=u32::MAX).map(Act::Take)),
                (2, gens::u32_range(0..=u32::MAX).map(Act::Wait)),
                // Up to about 30 years in one jump.
                (3, gens::u64_range(0..=1_000_000_000_000).map(Act::AdvanceMs)),
            ]);
            property((rate, gens::u32_range(0..=10), gens::vec(act, 0..=40)), |_cx, (rate, burst, acts): (f64, u32, Vec<Act>)| {
                let clock = Fake::default();
                let b = Bucket::new(rate, burst, Arc::new(clock.clone()));
                for act in &acts {
                    match *act {
                        Act::Take(n) => {
                            let before = b.available();
                            let took = b.allow_n(n);
                            prop_assert_eq!(took, before >= f64::from(n), "{act:?} with {before} available");
                        }
                        Act::Wait(n) => {
                            let before = b.available();
                            let wait = b.wait_time(n);
                            prop_assert_eq!(wait.is_zero(), before >= f64::from(n), "{act:?} waits {wait:?} with {before} available");
                        }
                        Act::AdvanceMs(ms) => clock.advance(Duration::from_millis(ms)),
                    }
                    let a = b.available();
                    prop_assert!((0.0..=f64::from(burst)).contains(&a), "available {a} outside [0, {burst}] after {act:?} at rate {rate}");
                }
            })
            .check();
        }
    }

    /// Found by the model test: a negative rate used to drain the bucket below zero.
    #[test]
    fn a_negative_rate_never_refills_or_drains() {
        let clock = Fake::default();
        let b = Bucket::new(-1.0, 2, Arc::new(clock.clone()));
        assert!(b.allow());
        clock.advance(Duration::from_secs(3600));
        assert!((b.available() - 1.0).abs() < 1e-9);
    }
}
