//! Concurrent load generation with live snapshots (port of golang-build's `cmd/loadgen` engine).
//!
//! [`start`] spawns `concurrency` workers that hit a [`Target`] until the duration elapses or
//! `max_requests` is reached. [`Run::snapshot`] is safe to call at any time for a live dashboard.

use crate::HttpClient;
use reseetz_core::clock::{SharedClock, System, lock};
use reseetz_core::quota::Quota;
use reseetz_core::stats::Latencies;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Something to send load at. Returns the response status, or an error description.
pub trait Target: Send + Sync + 'static {
    fn hit(&self) -> impl Future<Output = Result<u16, String>> + Send;
}

/// GETs a URL with an [`HttpClient`].
pub struct HttpTarget {
    pub client: HttpClient,
    pub url: String,
}

impl Target for HttpTarget {
    async fn hit(&self) -> Result<u16, String> {
        self.client.get(&self.url).await.map(|r| r.status.as_u16()).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub concurrency: usize,
    pub duration: Duration,
    /// Stop after this many requests in total (useful for deterministic tests).
    pub max_requests: Option<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Config { concurrency: 8, duration: Duration::from_secs(5), max_requests: None }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub elapsed: Duration,
    pub total: u64,
    pub errors: u64,
    pub statuses: BTreeMap<u16, u64>,
    pub rps: f64,
    pub mean: Duration,
    pub p50: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub done: bool,
    pub last_error: Option<String>,
}

pub struct Run {
    clock: SharedClock,
    started: Instant,
    finished: Mutex<Option<Instant>>,
    stats: Mutex<Latencies>,
    last_error: Mutex<Option<String>>,
    /// The request budget (`max_requests`) and the done flag, shared by the workers.
    quota: Quota,
    finished_tx: tokio::sync::watch::Sender<bool>,
}

impl Run {
    pub fn snapshot(&self) -> Snapshot {
        let mut stats = lock(&self.stats).clone();
        let done = self.quota.is_stopped();
        let end = lock(&self.finished).unwrap_or_else(|| self.clock.now());
        let elapsed = end.saturating_duration_since(self.started);
        let total = stats.count() as u64;
        Snapshot {
            elapsed,
            total,
            errors: stats.errors,
            statuses: stats.statuses.clone(),
            rps: if elapsed.is_zero() { 0.0 } else { total as f64 / elapsed.as_secs_f64() },
            mean: stats.mean(),
            p50: stats.percentile(50.0),
            p95: stats.percentile(95.0),
            p99: stats.percentile(99.0),
            done,
            last_error: lock(&self.last_error).clone(),
        }
    }

    pub fn is_done(&self) -> bool {
        self.quota.is_stopped()
    }

    /// Waits for every worker, then returns the final snapshot.
    pub async fn wait(&self) -> Snapshot {
        let mut rx = self.finished_tx.subscribe();
        let _ = rx.wait_for(|finished| *finished).await;
        self.snapshot()
    }

    /// Stops issuing new requests; in-flight ones still complete.
    pub fn stop(&self) {
        self.quota.stop();
    }

    fn finish(&self) {
        self.quota.stop();
        lock(&self.finished).get_or_insert_with(|| self.clock.now());
        self.finished_tx.send_replace(true);
    }
}

/// Starts a run on the current tokio runtime.
pub fn start<T: Target>(target: Arc<T>, cfg: Config) -> Arc<Run> {
    start_on(Arc::new(System), target, cfg)
}

/// [`start`], timed by `clock`.
fn start_on<T: Target>(clock: SharedClock, target: Arc<T>, cfg: Config) -> Arc<Run> {
    let run = Arc::new(Run {
        started: clock.now(),
        clock,
        finished: Mutex::new(None),
        stats: Mutex::default(),
        last_error: Mutex::new(None),
        quota: Quota::new(cfg.max_requests),
        finished_tx: tokio::sync::watch::channel(false).0,
    });
    let deadline = run.started + cfg.duration;
    let handles: Vec<_> = (0..cfg.concurrency.max(1))
        .map(|_| {
            let (run, target) = (run.clone(), target.clone());
            tokio::spawn(async move {
                // Batch samples locally and merge periodically: one lock per batch, not per request.
                let mut local = Latencies::default();
                while run.clock.now() < deadline && run.quota.take() {
                    let t = run.clock.now();
                    let result = target.hit().await;
                    let elapsed = run.clock.now().saturating_duration_since(t);
                    match result {
                        Ok(status) => local.record(elapsed, Some(status)),
                        Err(e) => {
                            local.record(elapsed, None);
                            *lock(&run.last_error) = Some(e);
                        }
                    }
                    if local.count() >= 32 {
                        lock(&run.stats).merge(&local);
                        local = Latencies::default();
                    }
                }
                lock(&run.stats).merge(&local);
            })
        })
        .collect();
    let watcher = run.clone();
    tokio::spawn(async move {
        for w in handles {
            let _ = w.await;
        }
        watcher.finish();
    });
    run
}

#[cfg(test)]
mod tests {
    use super::*;
    use reseetz_core::clock::Fake;
    use reseetz_core::wait::{Budget, until};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scripted {
        n: AtomicU64,
    }

    impl Target for Scripted {
        fn hit(&self) -> impl Future<Output = Result<u16, String>> + Send {
            let n = self.n.fetch_add(1, Ordering::Relaxed);
            async move {
                tokio::task::yield_now().await;
                match n % 10 {
                    0 => Err("boom".into()),
                    1 => Ok(500),
                    _ => Ok(200),
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stops_at_max_requests_and_tallies_statuses() {
        let run = start(
            Arc::new(Scripted { n: AtomicU64::new(0) }),
            Config { concurrency: 4, duration: Duration::from_secs(30), max_requests: Some(100) },
        );
        let snap = tokio::time::timeout(Duration::from_secs(5), run.wait()).await.expect("run finishes");
        assert!(snap.done);
        assert_eq!(snap.total, 100);
        assert_eq!(snap.errors, 10);
        assert_eq!(snap.statuses.get(&500), Some(&10));
        assert_eq!(snap.statuses.get(&200), Some(&80));
        assert_eq!(snap.last_error.as_deref(), Some("boom"));
        assert!(snap.p99 >= snap.p50);
    }

    #[tokio::test]
    async fn stop_ends_a_long_run() {
        let run = start(
            Arc::new(Scripted { n: AtomicU64::new(0) }),
            Config { concurrency: 2, duration: Duration::from_secs(60), max_requests: None },
        );
        let hits = || (run.snapshot().total > 0).then_some(());
        until(&System, &crate::TokioSleeper, "the first requests", Budget::TEST, hits).await.expect("requests are sent");
        run.stop();
        let snap = tokio::time::timeout(Duration::from_secs(5), run.wait()).await.expect("run stops");
        assert!(snap.done);
        assert!(snap.total > 0);
        assert!(snap.elapsed < Duration::from_secs(60));
    }

    /// Answers after `takes` on the fake clock.
    struct Slow {
        clock: Fake,
        takes: Duration,
    }

    impl Target for Slow {
        fn hit(&self) -> impl Future<Output = Result<u16, String>> + Send {
            self.clock.advance(self.takes);
            std::future::ready(Ok(200))
        }
    }

    #[tokio::test]
    async fn ends_when_its_duration_is_over_and_reports_by_the_same_clock() {
        let clock = Fake::default();
        let target = Arc::new(Slow { clock: clock.clone(), takes: Duration::from_secs(2) });
        // One more than fits, or a run that doesn't end by the fake clock would go on for a real minute.
        let cfg = Config { concurrency: 1, duration: Duration::from_secs(60), max_requests: Some(31) };
        let run = start_on(Arc::new(clock.clone()), target, cfg);
        let snap = tokio::time::timeout(Duration::from_secs(5), run.wait()).await.expect("run ends");
        assert_eq!(snap.total, 30);
        assert_eq!(snap.elapsed, Duration::from_secs(60));
        assert_eq!(snap.mean, Duration::from_secs(2));
        clock.advance(Duration::from_secs(60));
        assert_eq!(run.snapshot().elapsed, Duration::from_secs(60), "a finished run's time stands still");
    }
}
