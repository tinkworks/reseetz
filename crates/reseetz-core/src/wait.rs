//! Waiting on a condition with a deadline measured by a [`Clock`].
//!
//! For code and tests that can't use a fake clock end to end (real threads, sockets, processes):
//! wait on the event itself (a counter reached, a connection closed, a line logged) and keep wall
//! time only as a cap, so a loaded host is slower but not wrong. The deadline is read from the
//! clock, never counted in polls, and running out of it is an error that names what was awaited.
//! See `docs/timing-tests.md`.

use crate::clock::Clock;
use std::fmt;
use std::future::Future;
use std::time::Duration;

/// Waits for a duration. Code takes one instead of a runtime's own sleep: production passes the
/// tokio-backed `reseetz_client::TokioSleeper`, tests one that moves a fake clock.
pub trait Sleeper: Send + Sync {
    fn sleep(&self, d: Duration) -> impl Future<Output = ()> + Send;
}

/// How long to wait in all, and how long to sleep between checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Total wait before giving up. A timeout, not an expectation: size it for a loaded host.
    pub cap: Duration,
    /// Sleep between checks.
    pub poll: Duration,
}

impl Budget {
    /// A generous cap for a test waiting on something that should happen: 30 s, checked every 10 ms.
    /// A real hang still fails, just later; a slow host does not.
    pub const TEST: Budget = Budget { cap: Duration::from_secs(30), poll: Duration::from_millis(10) };
}

/// The cap ran out before the condition held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedOut {
    /// What was awaited, as the caller named it.
    pub what: String,
    /// Time spent waiting, by the clock.
    pub waited: Duration,
    /// How many times the condition was checked.
    pub checks: u32,
}

impl fmt::Display for TimedOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "timed out after {:?} ({} checks) waiting for {}", self.waited, self.checks, self.what)
    }
}

impl std::error::Error for TimedOut {}

/// What to do after a check that returned `None`.
enum Next {
    Sleep(Duration),
    GiveUp(TimedOut),
}

/// Tracks one wait: when it started and how many checks it made.
struct Wait<'a> {
    clock: &'a dyn Clock,
    what: &'a str,
    budget: Budget,
    start: std::time::Instant,
    checks: u32,
}

impl<'a> Wait<'a> {
    fn new(clock: &'a dyn Clock, what: &'a str, budget: Budget) -> Self {
        Wait { clock, what, budget, start: clock.now(), checks: 0 }
    }

    fn after_miss(&mut self) -> Next {
        self.checks = self.checks.saturating_add(1);
        let waited = self.clock.now().saturating_duration_since(self.start);
        match self.budget.cap.checked_sub(waited) {
            // Sleep at most to the deadline, so the last check lands on it.
            Some(left) if !left.is_zero() => Next::Sleep(self.budget.poll.min(left)),
            _ => Next::GiveUp(TimedOut { what: self.what.to_owned(), waited, checks: self.checks }),
        }
    }
}

/// Checks `check` until it returns `Some`, sleeping `budget.poll` between checks through
/// `sleeper`, for up to `budget.cap` by `clock`. Checks once more at the deadline before giving up.
pub async fn until<T, S: Sleeper>(
    clock: &dyn Clock,
    sleeper: &S,
    what: &str,
    budget: Budget,
    mut check: impl FnMut() -> Option<T>,
) -> Result<T, TimedOut> {
    let mut wait = Wait::new(clock, what, budget);
    loop {
        if let Some(v) = check() {
            return Ok(v);
        }
        match wait.after_miss() {
            Next::Sleep(d) => sleeper.sleep(d).await,
            Next::GiveUp(e) => return Err(e),
        }
    }
}

/// [`until`] for code on plain threads: `sleep` blocks the calling thread (pass
/// [`std::thread::sleep`]; tests can pass one that advances a fake clock).
pub fn until_blocking<T>(
    clock: &dyn Clock,
    mut sleep: impl FnMut(Duration),
    what: &str,
    budget: Budget,
    mut check: impl FnMut() -> Option<T>,
) -> Result<T, TimedOut> {
    let mut wait = Wait::new(clock, what, budget);
    loop {
        if let Some(v) = check() {
            return Ok(v);
        }
        match wait.after_miss() {
            Next::Sleep(d) => sleep(d),
            Next::GiveUp(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Fake, System};
    use crate::testutil::block_on;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, mpsc};

    const BUDGET: Budget = Budget { cap: Duration::from_secs(1), poll: Duration::from_millis(300) };

    /// A sleeper that moves a fake clock instead of waiting, and records each sleep.
    struct Advance {
        clock: Fake,
        slept: std::sync::Mutex<Vec<Duration>>,
    }

    impl Sleeper for Advance {
        fn sleep(&self, d: Duration) -> impl Future<Output = ()> + Send {
            self.clock.advance(d);
            crate::clock::lock(&self.slept).push(d);
            std::future::ready(())
        }
    }

    #[test]
    fn returns_the_value_on_the_first_check_without_sleeping() {
        let s = Advance { clock: Fake::default(), slept: std::sync::Mutex::default() };
        let got = block_on(until(&s.clock, &s, "ready", BUDGET, || Some(7)));
        assert_eq!(got, Ok(7));
        assert!(crate::clock::lock(&s.slept).is_empty());
    }

    #[test]
    fn sleeps_to_the_deadline_then_checks_once_more_before_naming_what_timed_out() {
        let s = Advance { clock: Fake::default(), slept: std::sync::Mutex::default() };
        let mut checks = 0;
        let got = block_on(until(&s.clock, &s, "the counter to reach 3", BUDGET, || {
            checks += 1;
            None::<()>
        }));
        // 300 + 300 + 300 + 100 ms: the last sleep is cut to the deadline, then one more check.
        let ms = |n| Duration::from_millis(n);
        assert_eq!(*crate::clock::lock(&s.slept), [ms(300), ms(300), ms(300), ms(100)]);
        assert_eq!(checks, 5);
        let e = got.expect_err("times out");
        assert_eq!(e, TimedOut { what: "the counter to reach 3".into(), waited: Duration::from_secs(1), checks: 5 });
        assert_eq!(e.to_string(), "timed out after 1s (5 checks) waiting for the counter to reach 3");
    }

    #[test]
    fn the_deadline_is_measured_by_the_clock_not_by_counting_checks() {
        // Each check takes 400 ms on a loaded host. Counting polls (cap / poll = 100 checks)
        // would wait 40 s; the clock stops after 3 checks, at 1.2 s.
        let clock = Fake::default();
        let mut checks = 0;
        let got = until_blocking(
            &clock,
            |_| {},
            "slow checks",
            Budget { cap: Duration::from_secs(1), poll: Duration::from_millis(10) },
            || {
                checks += 1;
                clock.advance(Duration::from_millis(400));
                None::<()>
            },
        );
        assert_eq!(checks, 3);
        assert_eq!(got.expect_err("times out").waited, Duration::from_millis(1200));
    }

    #[test]
    fn a_check_that_succeeds_late_still_returns_its_value() {
        let clock = Fake::default();
        let mut n = 0;
        let got = until_blocking(
            &clock,
            |d| clock.advance(d),
            "third check",
            BUDGET,
            || {
                n += 1;
                (n == 3).then_some(n)
            },
        );
        assert_eq!(got, Ok(3));
    }

    #[test]
    fn a_zero_cap_checks_exactly_once() {
        let clock = Fake::default();
        let mut checks = 0;
        let budget = Budget { cap: Duration::ZERO, poll: Duration::from_millis(10) };
        let got = until_blocking(
            &clock,
            |_| panic!("no sleep with a zero cap"),
            "x",
            budget,
            || {
                checks += 1;
                None::<()>
            },
        );
        assert_eq!((checks, got.expect_err("times out").checks), (1, 1));
    }

    /// The worked example from `docs/timing-tests.md`: a real thread, no fake clock, and nothing
    /// that depends on how fast the host is.
    ///
    /// - The producer starts only once the consumer has looked and seen nothing, so the test
    ///   always takes the slow order (wait, then the event), on a fast host as on a loaded one.
    ///   The start is triggered by the first observed check, not by a timer.
    /// - The consumer waits for the event (all items counted), not for a number of polls or a
    ///   span of wall time. Wall time is only the cap, sized for a starved CI runner.
    /// - Teardown joins the producer only after the event, so a hang fails by name in `until`
    ///   instead of blocking the job.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the worked example polls a real thread; `until_blocking` caps the wait by its event, not by the sleep"
    )]
    fn example_a_real_thread_is_awaited_by_its_event_not_by_wall_time() {
        const ITEMS: u32 = 50;
        let done = Arc::new(AtomicU32::new(0));
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let producer = std::thread::spawn({
            let done = done.clone();
            move || {
                go_rx.recv().expect("consumer said go");
                for _ in 0..ITEMS {
                    // Real work at whatever pace the host allows.
                    std::thread::yield_now();
                    done.fetch_add(1, Ordering::Release);
                }
            }
        });

        let mut go = Some(go_tx);
        let mut empty_checks = 0;
        let got = until_blocking(&System, std::thread::sleep, "the producer to finish", Budget::TEST, || {
            let n = done.load(Ordering::Acquire);
            if n == 0 {
                empty_checks += 1;
            }
            // Release the producer from the first check, after it has seen the empty state.
            if let Some(tx) = go.take() {
                tx.send(()).expect("producer is waiting");
            }
            (n == ITEMS).then_some(n)
        });

        assert_eq!(got, Ok(ITEMS));
        assert!(empty_checks >= 1, "the wait saw the state before the event");
        producer.join().expect("producer exits once it has counted every item");
    }
}
