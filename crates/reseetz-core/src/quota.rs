//! A quota of work shared by concurrent workers: each takes a ticket before every unit of work and
//! stops at its first refusal. `reseetz loadgen --requests N` issues exactly N requests across all its
//! workers through one.
//!
//! The protocol is these few atomic steps and nothing else, so loom can check every interleaving
//! of them in this one small crate (docs/verification.md):
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p reseetz-core --lib quota::
//! ```

#[cfg(all(loom, test))]
use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(all(loom, test)))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Debug)]
pub struct Quota {
    max: Option<u64>,
    taken: AtomicU64,
    stopped: AtomicBool,
}

impl Quota {
    /// At most `max` tickets in all (`None`: no limit), until [`Quota::stop`].
    pub fn new(max: Option<u64>) -> Self {
        Quota { max, taken: AtomicU64::new(0), stopped: AtomicBool::new(false) }
    }

    /// Takes a ticket for one unit of work. `false`: the quota is used up or stopped, and the
    /// worker should stop asking (each refusal still counts, so the counter stays below
    /// `max + workers`).
    pub fn take(&self) -> bool {
        // Nothing is published through the flag or the counter, so Relaxed is enough: the read-
        // modify-write alone makes sure two workers never both get the last ticket.
        if self.stopped.load(Ordering::Relaxed) {
            return false;
        }
        self.max.is_none_or(|max| self.taken.fetch_add(1, Ordering::Relaxed) < max)
    }

    /// Refuses every later [`Quota::take`]; work already started carries on.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn hands_out_max_tickets_then_refuses() {
        let q = Quota::new(Some(2));
        assert_eq!([q.take(), q.take(), q.take(), q.take()], [true, true, false, false]);
        assert!(!q.is_stopped(), "used up is not stopped");
    }

    #[test]
    fn stop_refuses_even_an_unlimited_quota() {
        let q = Quota::new(None);
        assert!((0..1000).all(|_| q.take()));
        q.stop();
        assert!(q.is_stopped());
        assert!(!q.take());
    }

    #[test]
    fn threads_share_exactly_max_tickets() {
        let q = Arc::new(Quota::new(Some(1000)));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let q = q.clone();
                std::thread::spawn(move || std::iter::from_fn(|| q.take().then_some(())).count())
            })
            .collect();
        let total: usize = workers.into_iter().map(|w| w.join().expect("worker")).sum();
        assert_eq!(total, 1000);
    }
}

/// Every interleaving of the atomic steps, under loom's model of the memory orderings. Run with
/// `RUSTFLAGS="--cfg loom"` (docs/verification.md); ordinary builds don't compile these.
#[cfg(all(test, loom))]
mod loom_tests {
    use super::*;
    use loom::sync::Arc;
    use loom::thread;

    /// Each worker takes tickets until refused; returns how many it got.
    fn drain(q: &Quota) -> u64 {
        let mut n = 0;
        while q.take() {
            n += 1;
        }
        n
    }

    #[test]
    fn workers_share_exactly_max_tickets() {
        loom::model(|| {
            let q = Arc::new(Quota::new(Some(2)));
            let others: Vec<_> = (0..2)
                .map(|_| {
                    let q = q.clone();
                    thread::spawn(move || drain(&q))
                })
                .collect();
            let mine = drain(&q);
            let total = mine + others.into_iter().map(|t| t.join().expect("worker")).sum::<u64>();
            assert_eq!(total, 2, "tickets handed out");
        });
    }

    #[test]
    fn a_stop_racing_the_workers_never_overspends_and_sticks() {
        loom::model(|| {
            let q = Arc::new(Quota::new(Some(2)));
            let worker = {
                let q = q.clone();
                thread::spawn(move || drain(&q))
            };
            q.stop();
            let after = q.take();
            let got = worker.join().expect("worker");
            assert!(got <= 2, "{got} tickets from a quota of 2");
            assert!(!after, "a take after stop() in the same thread is refused");
            assert!(!q.take(), "and so is every take after joining");
        });
    }

    /// What `take` must not become: a load, a compare and a store. loom finds the interleaving
    /// where two workers both read 1 of 2 and both take the last ticket; this test proves the
    /// model would catch that regression.
    #[test]
    #[should_panic(expected = "tickets handed out")]
    fn a_check_then_act_quota_is_caught() {
        fn racy_take(taken: &AtomicU64, max: u64) -> bool {
            let n = taken.load(Ordering::SeqCst);
            if n >= max {
                return false;
            }
            taken.store(n + 1, Ordering::SeqCst);
            true
        }
        loom::model(|| {
            let taken = Arc::new(AtomicU64::new(0));
            let other = {
                let taken = taken.clone();
                thread::spawn(move || u64::from(racy_take(&taken, 1)))
            };
            let total = u64::from(racy_take(&taken, 1)) + other.join().expect("worker");
            assert_eq!(total, 1, "tickets handed out");
        });
    }
}
