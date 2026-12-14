//! Circuit breaker: after `threshold` consecutive failures the breaker opens and calls fail fast
//! with [`Error::Open`]; after `cooldown` one probe is let through (half-open), and its result
//! closes or re-opens the breaker.

use crate::clock::{SharedClock, lock};
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    /// Rejected without calling the operation.
    Open,
    /// The operation ran and failed.
    Inner(E),
}

impl<E: std::fmt::Display> std::fmt::Display for Error<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Open => f.write_str("circuit breaker is open"),
            Error::Inner(e) => e.fmt(f),
        }
    }
}

impl<E: std::fmt::Debug + std::fmt::Display> std::error::Error for Error<E> {}

struct Inner {
    state: State,
    failures: u32,
    opened_at: Option<Instant>,
    probing: bool,
}

type Listener = Box<dyn Fn(State, State) + Send + Sync>;

pub struct Breaker {
    threshold: u32,
    cooldown: Duration,
    clock: SharedClock,
    inner: Mutex<Inner>,
    on_change: Option<Listener>,
}

impl Breaker {
    pub fn new(threshold: u32, cooldown: Duration, clock: SharedClock) -> Self {
        Breaker {
            threshold: threshold.max(1),
            cooldown,
            clock,
            inner: Mutex::new(Inner { state: State::Closed, failures: 0, opened_at: None, probing: false }),
            on_change: None,
        }
    }

    #[must_use]
    /// Called with `(from, to)` on every transition.
    pub fn on_state_change(mut self, f: impl Fn(State, State) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Box::new(f));
        self
    }

    pub fn state(&self) -> State {
        let mut inner = lock(&self.inner);
        self.refresh(&mut inner);
        inner.state
    }

    fn set(&self, inner: &mut Inner, to: State) {
        let from = inner.state;
        if from != to {
            inner.state = to;
            if let Some(f) = &self.on_change {
                f(from, to);
            }
        }
    }

    fn refresh(&self, inner: &mut Inner) {
        if inner.state == State::Open && inner.opened_at.is_some_and(|t| self.clock.now().duration_since(t) >= self.cooldown) {
            self.set(inner, State::HalfOpen);
        }
    }

    /// Admission check; returns whether this call is the half-open probe.
    fn admit(&self) -> Option<bool> {
        let mut inner = lock(&self.inner);
        self.refresh(&mut inner);
        match inner.state {
            State::Closed => Some(false),
            State::Open => None,
            State::HalfOpen if inner.probing => None,
            State::HalfOpen => {
                inner.probing = true;
                Some(true)
            }
        }
    }

    fn record(&self, probe: bool, ok: bool) {
        let mut inner = lock(&self.inner);
        if probe {
            inner.probing = false;
        }
        if ok {
            inner.failures = 0;
            self.set(&mut inner, State::Closed);
            return;
        }
        inner.failures += 1;
        if probe || inner.failures >= self.threshold {
            inner.opened_at = Some(self.clock.now());
            self.set(&mut inner, State::Open);
        }
    }

    /// Runs `op` if the breaker admits it. `is_failure` decides which errors count (e.g. a 404
    /// shouldn't trip the breaker).
    pub async fn call<T, E, Fut>(&self, op: impl FnOnce() -> Fut, is_failure: impl Fn(&E) -> bool) -> Result<T, Error<E>>
    where
        Fut: Future<Output = Result<T, E>>,
    {
        let probe = self.admit().ok_or(Error::Open)?;
        // A half-open probe whose future is dropped (a timeout, a cancelled request) or whose
        // operation panics never reaches `record`; without this the breaker would keep its one
        // probe slot taken and reject every call from then on.
        let mut slot = ProbeSlot { breaker: self, held: probe };
        let result = op().await;
        slot.held = false;
        let ok = match &result {
            Ok(_) => true,
            Err(e) => !is_failure(e),
        };
        self.record(probe, ok);
        result.map_err(Error::Inner)
    }
}

/// Frees the half-open probe slot if the probe ends without a result.
struct ProbeSlot<'a> {
    breaker: &'a Breaker,
    held: bool,
}

impl Drop for ProbeSlot<'_> {
    fn drop(&mut self) {
        if self.held {
            lock(&self.breaker.inner).probing = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Fake;
    use crate::testutil::block_on;
    use std::sync::Arc;

    fn fail(b: &Breaker) -> Result<(), Error<&'static str>> {
        block_on(b.call(|| async { Err::<(), _>("boom") }, |_| true))
    }
    fn succeed(b: &Breaker) -> Result<(), Error<&'static str>> {
        block_on(b.call(|| async { Ok::<_, &str>(()) }, |_| true))
    }

    #[test]
    fn opens_after_threshold_then_half_opens_after_cooldown() {
        let clock = Fake::default();
        let changes = Arc::new(Mutex::new(Vec::new()));
        let seen = changes.clone();
        let b = Breaker::new(3, Duration::from_secs(10), Arc::new(clock.clone()))
            .on_state_change(move |from, to| seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((from, to)));

        for _ in 0..3 {
            assert_eq!(fail(&b), Err(Error::Inner("boom")));
        }
        assert_eq!(b.state(), State::Open);
        assert_eq!(succeed(&b), Err(Error::Open));

        clock.advance(Duration::from_secs(10));
        assert_eq!(b.state(), State::HalfOpen);
        assert_eq!(fail(&b), Err(Error::Inner("boom")));
        assert_eq!(b.state(), State::Open, "a failed probe re-opens");

        clock.advance(Duration::from_secs(10));
        assert_eq!(succeed(&b), Ok(()));
        assert_eq!(b.state(), State::Closed);
        let log = changes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert_eq!(log.first(), Some(&(State::Closed, State::Open)));
        assert_eq!(log.last(), Some(&(State::HalfOpen, State::Closed)));
    }

    #[test]
    fn non_failures_do_not_trip_and_success_resets() {
        let b = Breaker::new(2, Duration::from_secs(1), Arc::new(Fake::default()));
        for _ in 0..5 {
            let r = block_on(b.call(|| async { Err::<(), _>(404) }, |code| *code >= 500));
            assert_eq!(r, Err(Error::Inner(404)));
        }
        assert_eq!(b.state(), State::Closed);
        let _ = fail(&b);
        let _ = succeed(&b);
        let _ = fail(&b);
        assert_eq!(b.state(), State::Closed, "streak reset by the success");
    }

    /// Found by the model test below: a cancelled probe used to hold the probe slot forever.
    #[test]
    fn a_cancelled_probe_frees_the_slot() {
        let clock = Fake::default();
        let b = Breaker::new(1, Duration::from_secs(10), Arc::new(clock.clone()));
        let _ = fail(&b);
        clock.advance(Duration::from_secs(10));
        {
            let probe = b.call(std::future::pending::<Result<(), &str>>, |_| true);
            let mut probe = std::pin::pin!(probe);
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(probe.as_mut().poll(&mut cx).is_pending(), "the probe is admitted");
        }
        assert_eq!(succeed(&b), Ok(()), "the next call is the new probe");
        assert_eq!(b.state(), State::Closed);
    }

    #[test]
    fn only_one_probe_is_admitted_at_a_time() {
        let clock = Fake::default();
        let b = Breaker::new(1, Duration::from_secs(10), Arc::new(clock.clone()));
        let _ = fail(&b);
        clock.advance(Duration::from_secs(10));
        let mut probe = std::pin::pin!(b.call(std::future::pending::<Result<(), &str>>, |_| true));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(probe.as_mut().poll(&mut cx).is_pending(), "the probe is admitted");
        assert_eq!(succeed(&b), Err(Error::Open), "a second call waits for the probe's result");
        assert_eq!(b.state(), State::HalfOpen);
    }

    /// Model test (tear-pbt): any sequence of successes, counted and uncounted failures, calls
    /// cancelled mid-flight and clock jumps, under a fake clock. A call is rejected exactly when
    /// the breaker last reported opening less than `cooldown` ago; otherwise it is admitted.
    /// Replay a failure with the `PBT_REPLAY=tpbt2_...` line it prints.
    mod model {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        #[derive(Clone, Debug)]
        enum Act {
            Succeed,
            Fail,
            /// An error that `is_failure` doesn't count.
            Ignored,
            /// The caller drops the call's future while the operation is still running.
            Cancel,
            AdvanceMs(u64),
        }

        const COOLDOWN_MS: u64 = 10_000;

        fn acts() -> Gen<Vec<Act>> {
            let act = gens::frequency([
                (3, gens::constant(Act::Succeed)),
                (4, gens::constant(Act::Fail)),
                (1, gens::constant(Act::Ignored)),
                (2, gens::constant(Act::Cancel)),
                (3, gens::u64_range(0..=3 * COOLDOWN_MS).map(Act::AdvanceMs)),
                // Exactly the cooldown, and one short of it: the boundary.
                (1, gens::constant(Act::AdvanceMs(COOLDOWN_MS))),
                (1, gens::constant(Act::AdvanceMs(COOLDOWN_MS - 1))),
            ]);
            gens::vec(act, 0..=60)
        }

        /// Starts a call whose operation never finishes, polls it once, then drops it.
        fn cancel(b: &Breaker, ran: &mut bool) {
            let fut = b.call(
                || {
                    *ran = true;
                    std::future::pending::<Result<(), &str>>()
                },
                |_| true,
            );
            let mut fut = std::pin::pin!(fut);
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            // Pending if admitted (the operation never finishes), Ready(Err(Open)) if rejected.
            let _ = fut.as_mut().poll(&mut cx);
        }

        #[test]
        fn rejects_exactly_within_the_cooldown_after_opening() {
            property((gens::u32_range(1..=5), acts()), |cx, (threshold, acts): (u32, Vec<Act>)| {
                let clock = Fake::default();
                let now_ms = Arc::new(Mutex::new(0u64));
                let opened_at = Arc::new(Mutex::new(None::<u64>));
                let (now, opened) = (now_ms.clone(), opened_at.clone());
                let b =
                    Breaker::new(threshold, Duration::from_millis(COOLDOWN_MS), Arc::new(clock.clone())).on_state_change(move |_, to| {
                        let t = *lock(&now);
                        match to {
                            State::Open => *lock(&opened) = Some(t),
                            State::Closed => *lock(&opened) = None,
                            State::HalfOpen => {}
                        }
                    });
                for (step, act) in acts.iter().enumerate() {
                    if let Act::AdvanceMs(ms) = act {
                        clock.advance(Duration::from_millis(*ms));
                        *lock(&now_ms) += ms;
                        continue;
                    }
                    let t = *lock(&now_ms);
                    let should_reject = lock(&opened_at).is_some_and(|o| t < o + COOLDOWN_MS);
                    let mut ran = false;
                    match act {
                        Act::Succeed | Act::Fail | Act::Ignored => {
                            let ok = matches!(act, Act::Succeed);
                            let counted = matches!(act, Act::Fail);
                            let _ = block_on(b.call(
                                || {
                                    ran = true;
                                    async move { if ok { Ok(()) } else { Err("boom") } }
                                },
                                move |_| counted,
                            ));
                        }
                        Act::Cancel => cancel(&b, &mut ran),
                        Act::AdvanceMs(_) => unreachable!(),
                    }
                    if matches!(act, Act::Cancel) && ran && lock(&opened_at).is_some() {
                        cx.collect("cancelled a half-open probe");
                    }
                    prop_assert_eq!(!ran, should_reject, "step {step} {act:?} at {t} ms: ran={ran}, opened_at={:?}", *lock(&opened_at));
                }
            })
            // The generator must reach the interesting case, not just pass.
            .cover("cancelled a half-open probe", 1.0)
            .check();
        }
    }
}
