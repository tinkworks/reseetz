//! Job metrics for `/metrics`: throughput by kind, run latency and queue depth.
//!
//! Register once per process with [`JobMetrics::register`] (the server's registry), then hand
//! clones to the [`Client`](crate::Client) and the [`Runner`](crate::Runner). Labels stay bounded:
//! `kind` is a registered `JobArgs::KIND` (`unregistered` for rows no worker knows), `state` is a
//! job state.

use crate::Counts;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;
use std::time::Duration;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct KindLabels {
    pub kind: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct StateLabels {
    pub state: String,
}

fn run_histogram() -> Histogram {
    // 1 ms … ~2 min.
    Histogram::new(exponential_buckets(0.001, 2.0, 18))
}

#[derive(Clone)]
pub struct JobMetrics {
    pub enqueued: Family<KindLabels, Counter>,
    pub completed: Family<KindLabels, Counter>,
    /// Failed attempts, including the last one of a discarded job.
    pub failed: Family<KindLabels, Counter>,
    /// Jobs that used up their attempts.
    pub discarded: Family<KindLabels, Counter>,
    pub run_duration: Family<KindLabels, Histogram>,
    /// Jobs by state, refreshed by the runner's maintenance pass.
    pub depth: Family<StateLabels, Gauge>,
}

impl Default for JobMetrics {
    fn default() -> Self {
        JobMetrics {
            enqueued: Family::default(),
            completed: Family::default(),
            failed: Family::default(),
            discarded: Family::default(),
            run_duration: Family::new_with_constructor(run_histogram as fn() -> Histogram),
            depth: Family::default(),
        }
    }
}

impl JobMetrics {
    /// New metrics registered under `jobs_` in `registry`.
    pub fn register(registry: &mut Registry) -> Self {
        let m = JobMetrics::default();
        let r = registry.sub_registry_with_prefix("jobs");
        r.register("enqueued", "Jobs inserted, by kind (duplicates excluded)", m.enqueued.clone());
        r.register("completed", "Jobs completed, by kind", m.completed.clone());
        r.register("failed", "Job attempts that failed or timed out, by kind", m.failed.clone());
        r.register("discarded", "Jobs discarded after their last attempt, by kind", m.discarded.clone());
        r.register("run_duration_seconds", "Job run time per attempt, by kind", m.run_duration.clone());
        r.register("depth", "Jobs by state (available includes scheduled and retrying)", m.depth.clone());
        m
    }

    fn kind(kind: &str) -> KindLabels {
        KindLabels { kind: kind.to_string() }
    }

    pub(crate) fn enqueued(&self, kind: &str) {
        self.enqueued.get_or_create(&Self::kind(kind)).inc();
    }

    pub(crate) fn ran(&self, kind: &str, elapsed: Duration) {
        self.run_duration.get_or_create(&Self::kind(kind)).observe(elapsed.as_secs_f64());
    }

    pub(crate) fn completed(&self, kind: &str) {
        self.completed.get_or_create(&Self::kind(kind)).inc();
    }

    pub(crate) fn failed(&self, kind: &str, discarded: bool) {
        self.failed.get_or_create(&Self::kind(kind)).inc();
        if discarded {
            self.discarded.get_or_create(&Self::kind(kind)).inc();
        }
    }

    pub(crate) fn set_depth(&self, c: &Counts) {
        for (state, n) in [
            ("available", c.available),
            ("running", c.running),
            ("completed", c.completed),
            ("discarded", c.discarded),
            ("cancelled", c.cancelled),
        ] {
            self.depth.get_or_create(&StateLabels { state: state.to_string() }).set(i64::try_from(n).unwrap_or(i64::MAX));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_under_jobs_prefix() {
        let mut reg = Registry::with_prefix("reseetz");
        let m = JobMetrics::register(&mut reg);
        m.enqueued("ping");
        m.ran("ping", Duration::from_millis(3));
        m.completed("ping");
        m.failed("flaky", true);
        m.set_depth(&Counts { available: 2, ..Counts::default() });
        let mut out = String::new();
        prometheus_client::encoding::text::encode(&mut out, &reg).expect("encode");
        for want in [
            r#"reseetz_jobs_enqueued_total{kind="ping"} 1"#,
            r#"reseetz_jobs_completed_total{kind="ping"} 1"#,
            r#"reseetz_jobs_failed_total{kind="flaky"} 1"#,
            r#"reseetz_jobs_discarded_total{kind="flaky"} 1"#,
            r#"reseetz_jobs_run_duration_seconds_count{kind="ping"} 1"#,
            r#"reseetz_jobs_depth{state="available"} 2"#,
        ] {
            assert!(out.contains(want), "missing {want} in:\n{out}");
        }
    }
}
