//! The [`Store`] contract as a suite any store runs: in-module against [`MemStore`](crate::MemStore),
//! and in the e2e integration job against `PgStore` (feature `conformance`).
//!
//! Time moves through [`Harness::advance`]: the fake clock for `MemStore`, shifting every stored
//! timestamp back for Postgres. No check sleeps; the only wait is the LISTEN wakeup, bounded by a
//! deadline.

use crate::{InsertOpts, JobArgs, JobId, NewJob, PingArgs, RawJob, Store, Unique};
use reseetz_core::cache::BoxFut;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// A store under test.
pub trait Harness: Send + Sync {
    /// The store, emptied of jobs and periodic state.
    fn fresh(&self) -> BoxFut<'_, Arc<dyn Store>>;
    /// The store's notion of now (for unique windows and periodic deadlines).
    fn now(&self) -> SystemTime;
    /// Moves the store's time forward by `d`.
    fn advance(&self, d: Duration) -> BoxFut<'_, ()>;
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Plain(u32);

impl JobArgs for Plain {
    const KIND: &'static str = "conformance_plain";
    fn opts() -> InsertOpts {
        InsertOpts { max_attempts: 2, ..InsertOpts::default() }
    }
}

const Q: &str = "default";

async fn insert(s: &Arc<dyn Store>, job: NewJob) -> Option<JobId> {
    s.insert(job).await.expect("insert")
}

async fn plain(h: &impl Harness, s: &Arc<dyn Store>, n: u32, opts: InsertOpts) -> Option<JobId> {
    insert(s, NewJob::with_opts(&Plain(n), opts, h.now()).expect("job")).await
}

async fn fetch(s: &Arc<dyn Store>, limit: u32) -> Vec<RawJob> {
    s.fetch(Q, limit, "conformance").await.expect("fetch")
}

/// Runs every check, each on a fresh store.
/// A retry or snooze of `Duration::MAX` (a handler that means "never") schedules the job far out
/// instead of failing or panicking: clamped to [`crate::NEVER`] by every store.
pub async fn a_huge_delay_schedules_the_job_far_out(h: &impl Harness) {
    let s = h.fresh().await;
    plain(h, &s, 1, InsertOpts { max_attempts: 2, ..InsertOpts::default() }).await;
    plain(h, &s, 2, InsertOpts::default()).await;
    let got = fetch(&s, 2).await;
    assert_eq!(got.len(), 2);
    s.fail(&got[0], "boom", Duration::MAX).await.expect("fail with Duration::MAX");
    s.snooze(&got[1], Duration::MAX).await.expect("snooze with Duration::MAX");
    h.advance(Duration::from_hours(24 * 365)).await;
    assert_eq!(fetch(&s, 2).await.len(), 0, "not due for centuries");
    let c = s.counts().await.expect("counts");
    assert_eq!((c.available, c.running), (2, 0));
}

pub async fn run_all(h: &impl Harness) {
    retries_with_backoff_then_discards(h).await;
    priority_scheduling_and_snooze(h).await;
    rescue_makes_stuck_jobs_runnable(h).await;
    rescue_discards_a_job_on_its_last_attempt(h).await;
    a_huge_delay_schedules_the_job_far_out(h).await;
    uniqueness_by_args_and_period(h).await;
    claims_under_contention_are_exclusive(h).await;
    periodic_tick_runs_exactly_once(h).await;
    clean_deletes_only_old_finished_jobs(h).await;
    insert_wakes_workers(h).await;
}

pub async fn retries_with_backoff_then_discards(h: &impl Harness) {
    let s = h.fresh().await;
    let opts = Plain::opts();
    let id = plain(h, &s, 1, opts).await.expect("id");
    let job = fetch(&s, 10).await.remove(0);
    assert_eq!((job.id, job.attempt, job.max_attempts), (id, 1, 2));
    s.fail(&job, "boom", Duration::from_secs(10)).await.expect("fail");
    assert!(fetch(&s, 10).await.is_empty(), "not before the backoff");
    assert_eq!(s.counts().await.expect("counts").available, 1, "retrying is available");
    h.advance(Duration::from_secs(11)).await;
    let job = fetch(&s, 10).await.remove(0);
    assert_eq!(job.attempt, 2);
    s.fail(&job, "boom again", Duration::from_secs(10)).await.expect("fail");
    let c = s.counts().await.expect("counts");
    assert_eq!((c.available, c.running, c.discarded), (0, 0, 1), "attempts used up");
    // Outcomes only apply to running jobs.
    s.complete(&job).await.expect("complete is a no-op");
    assert_eq!(s.counts().await.expect("counts").discarded, 1);
}

pub async fn priority_scheduling_and_snooze(h: &impl Harness) {
    let s = h.fresh().await;
    let later = InsertOpts { scheduled_at: Some(h.now() + Duration::from_secs(60)), ..InsertOpts::default() };
    plain(h, &s, 1, later).await;
    plain(h, &s, 2, InsertOpts::default()).await;
    plain(h, &s, 3, InsertOpts { priority: 0, ..InsertOpts::default() }).await;
    let first = fetch(&s, 1).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].args, serde_json::json!(3), "priority first");
    // Several rows from an UPDATE ... RETURNING need no particular order; sort the claimed ids.
    let mut got: Vec<u64> = fetch(&s, 10).await.into_iter().map(|j| j.args.as_u64().expect("arg id")).collect();
    got.sort_unstable();
    assert_eq!(got, vec![2], "the available job is claimed; the scheduled job is not yet");
    assert!(s.fetch("other", 10, "conformance").await.expect("fetch").is_empty(), "queues are separate");
    h.advance(Duration::from_secs(61)).await;
    let job = fetch(&s, 10).await.remove(0);
    assert_eq!(job.args, serde_json::json!(1), "scheduled job runs once due");

    s.snooze(&job, Duration::from_secs(5)).await.expect("snooze");
    assert!(fetch(&s, 1).await.is_empty(), "snoozed");
    h.advance(Duration::from_secs(6)).await;
    let job = fetch(&s, 1).await.remove(0);
    assert_eq!(job.attempt, 1, "snooze doesn't consume an attempt");
}

pub async fn rescue_makes_stuck_jobs_runnable(h: &impl Harness) {
    let s = h.fresh().await;
    plain(h, &s, 1, InsertOpts::default()).await;
    let job = fetch(&s, 1).await.remove(0);
    assert_eq!(s.rescue(Duration::from_secs(300)).await, Ok(0), "not stuck yet");
    h.advance(Duration::from_secs(301)).await;
    assert_eq!(s.rescue(Duration::from_secs(300)).await, Ok(1));
    let again = fetch(&s, 1).await.remove(0);
    assert_eq!((again.id, again.attempt), (job.id, 2), "a rescued run counts as an attempt");
}

/// A job whose worker died on its last attempt is discarded, not run again: a job that kills its
/// worker every time (a poison pill) would otherwise be rescued and retried forever.
pub async fn rescue_discards_a_job_on_its_last_attempt(h: &impl Harness) {
    let s = h.fresh().await;
    plain(h, &s, 1, InsertOpts { max_attempts: 1, ..InsertOpts::default() }).await;
    let job = fetch(&s, 1).await.remove(0);
    assert_eq!((job.attempt, job.max_attempts), (1, 1));
    h.advance(Duration::from_secs(301)).await;
    assert_eq!(s.rescue(Duration::from_secs(300)).await, Ok(1));
    let c = s.counts().await.expect("counts");
    assert_eq!((c.available, c.running, c.discarded), (0, 0, 1), "no attempts left");
    assert_eq!(fetch(&s, 1).await.len(), 0, "nothing to run");
}

pub async fn uniqueness_by_args_and_period(h: &impl Harness) {
    let s = h.fresh().await;
    let ping = PingArgs { message: "conformance".into() };
    let job = || NewJob::from_args(&ping, h.now()).expect("job");
    assert!(insert(&s, job()).await.is_some());
    assert_eq!(insert(&s, job()).await, None, "deduped while pending");
    let running = fetch(&s, 1).await.remove(0);
    s.complete(&running).await.expect("complete");
    assert_eq!(insert(&s, job()).await, None, "period key kept after completion");

    let by_args = InsertOpts { unique: Unique::ByArgs, ..InsertOpts::default() };
    assert!(plain(h, &s, 5, by_args.clone()).await.is_some());
    assert_eq!(plain(h, &s, 5, by_args.clone()).await, None, "deduped while pending");
    assert!(plain(h, &s, 6, by_args.clone()).await.is_some(), "other args are another job");
    let mut both = fetch(&s, 2).await;
    s.complete(&both.remove(0)).await.expect("complete");
    assert!(plain(h, &s, 5, by_args.clone()).await.is_some(), "args-only key released on completion");
    s.fail(&both.remove(0), "x", Duration::ZERO).await.expect("fail");
    assert_eq!(plain(h, &s, 6, by_args).await, None, "a retrying job still holds its key");
}

pub async fn claims_under_contention_are_exclusive(h: &impl Harness) {
    const JOBS: u32 = 60;
    const FETCHERS: usize = 8;
    let s = h.fresh().await;
    for n in 0..JOBS {
        plain(h, &s, n, InsertOpts::default()).await;
    }
    let mut set = tokio::task::JoinSet::new();
    for w in 0..FETCHERS {
        let s = s.clone();
        set.spawn(async move {
            let name = format!("conformance-{w}");
            let mut mine = Vec::new();
            loop {
                let got = s.fetch(Q, 3, &name).await.expect("fetch");
                if got.is_empty() {
                    return mine;
                }
                mine.extend(got.into_iter().map(|j| j.id));
            }
        });
    }
    let mut seen = HashSet::new();
    let mut total = 0;
    while let Some(ids) = set.join_next().await {
        for id in ids.expect("fetcher") {
            total += 1;
            assert!(seen.insert(id), "job {id} claimed twice");
        }
    }
    assert_eq!(total, JOBS as usize, "every job claimed once");
    assert_eq!(s.counts().await.expect("counts").running, u64::from(JOBS));
}

pub async fn periodic_tick_runs_exactly_once(h: &impl Harness) {
    const NODES: usize = 8;
    let s = h.fresh().await;
    let tick = async |next: SystemTime| -> usize {
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..NODES {
            let s = s.clone();
            set.spawn(async move { s.tick_periodic("conformance", next).await.expect("tick") });
        }
        let mut won = 0;
        while let Some(w) = set.join_next().await {
            won += usize::from(w.expect("node"));
        }
        won
    };
    let next = h.now() + Duration::from_secs(60);
    assert_eq!(tick(next).await, 1, "the first tick runs on exactly one node");
    assert_eq!(tick(next).await, 0, "not due again yet");
    h.advance(Duration::from_secs(61)).await;
    assert_eq!(tick(h.now() + Duration::from_secs(60)).await, 1, "the next tick, once");
    assert_eq!(s.tick_periodic("conformance-other", next).await, Ok(true), "names are separate");
}

pub async fn clean_deletes_only_old_finished_jobs(h: &impl Harness) {
    let s = h.fresh().await;
    for n in 0..3 {
        plain(h, &s, n, InsertOpts { max_attempts: 1, ..InsertOpts::default() }).await;
    }
    let mut jobs = fetch(&s, 2).await;
    s.complete(&jobs.remove(0)).await.expect("complete");
    s.fail(&jobs.remove(0), "x", Duration::ZERO).await.expect("discard");
    assert_eq!(s.clean(Duration::from_secs(600)).await, Ok(0), "finished too recently");
    h.advance(Duration::from_secs(601)).await;
    assert_eq!(s.clean(Duration::from_secs(600)).await, Ok(2), "completed and discarded go");
    let c = s.counts().await.expect("counts");
    assert_eq!((c.available, c.completed, c.discarded), (1, 0, 0), "pending jobs stay");
}

pub async fn insert_wakes_workers(h: &impl Harness) {
    let s = h.fresh().await;
    let mut rx = s.wakeups();
    rx.mark_unchanged();
    plain(h, &s, 1, InsertOpts::default()).await;
    tokio::time::timeout(Duration::from_secs(10), rx.changed()).await.expect("a wakeup within 10s").expect("store alive");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemStore;
    use reseetz_core::clock::{Clock, Fake};
    use std::time::UNIX_EPOCH;

    struct Mem(Fake);

    impl Harness for Mem {
        fn fresh(&self) -> BoxFut<'_, Arc<dyn Store>> {
            let s: Arc<dyn Store> = Arc::new(MemStore::new(Arc::new(self.0.clone())));
            Box::pin(std::future::ready(s))
        }
        fn now(&self) -> SystemTime {
            UNIX_EPOCH + self.0.unix()
        }
        fn advance(&self, d: Duration) -> BoxFut<'_, ()> {
            self.0.advance(d);
            Box::pin(std::future::ready(()))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn mem_store_meets_the_contract() {
        run_all(&Mem(Fake::default())).await;
    }
}
