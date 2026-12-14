//! Health probes. Probes run in parallel with a per-probe timeout, so a report costs the slowest
//! probe, not the sum.

use reseetz_core::clock::Clock;
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub type ProbeFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

pub trait Probe: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn check(&self) -> ProbeFuture<'_>;
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, optional_fields))] // strip:web
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    pub name: String,
    pub healthy: bool,
    pub latency_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub err: Option<String>,
}

pub(crate) async fn run_all(probes: &[Arc<dyn Probe>], timeout: Duration, clock: &dyn Clock) -> Vec<ProbeResult> {
    futures_util::future::join_all(probes.iter().map(|p| async move {
        let start = clock.now();
        let outcome = match tokio::time::timeout(timeout, p.check()).await {
            Ok(r) => r,
            Err(_) => Err(format!("timed out after {timeout:?}")),
        };
        ProbeResult {
            name: p.name().to_string(),
            healthy: outcome.is_ok(),
            latency_ns: u64::try_from(clock.now().saturating_duration_since(start).as_nanos()).unwrap_or(u64::MAX),
            err: outcome.err(),
        }
    }))
    .await
}
