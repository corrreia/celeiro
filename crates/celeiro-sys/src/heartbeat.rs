use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use celeiro_router::{Health, Stats, WorkerStats};

use crate::process::{ProcessReport, ProcessSampler};
use crate::telemetry::{Telemetry, TelemetryReport};
use celeiro_storage::Store;
use serde::{Deserialize, Serialize};

/// What a node publishes to `nodes/<node>.json`. Counters are cumulative
/// since `started_ms`; a restart resets them (Prometheus-style).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeReport {
    pub node: String,
    pub celeiro_version: String,
    pub started_ms: u64,
    pub updated_ms: u64,
    /// Seconds between heartbeats, so readers can judge staleness.
    pub interval_s: u64,
    pub generation: u64,
    /// Whether the node should get traffic (what its `/healthz` says).
    #[serde(default)]
    pub health: Health,
    pub workers_loaded: u64,
    pub workerd_restarts: u64,
    pub generation_failures: u64,
    pub unrouted_requests: u64,
    pub workers: BTreeMap<String, WorkerStats>,
    /// Invocations and binding calls, from workerd's traces.
    #[serde(default)]
    pub telemetry: TelemetryReport,
    #[serde(default)]
    pub process: ProcessReport,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn node_key(node: &str) -> String {
    format!("nodes/{node}.json")
}

pub async fn heartbeat(
    store: Store,
    stats: Arc<Stats>,
    telemetry: Arc<Telemetry>,
    node: String,
    interval: Duration,
) -> anyhow::Result<()> {
    let started_ms = now_ms();
    let mut sampler = ProcessSampler::default();
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let report = NodeReport {
            node: node.clone(),
            celeiro_version: env!("CARGO_PKG_VERSION").to_string(),
            started_ms,
            updated_ms: now_ms(),
            interval_s: interval.as_secs(),
            generation: Stats::get(&stats.generation),
            health: stats.health(),
            workers_loaded: Stats::get(&stats.workers_loaded),
            workerd_restarts: Stats::get(&stats.workerd_restarts),
            generation_failures: Stats::get(&stats.generation_failures),
            unrouted_requests: Stats::get(&stats.unrouted),
            workers: stats.workers(),
            telemetry: telemetry.report(),
            process: sampler.sample(),
        };
        match serde_json::to_vec(&report) {
            Ok(json) => {
                if let Err(e) = store.put(&node_key(&node), json.into()).await {
                    tracing::warn!(error = %format!("{e:#}"), "heartbeat write failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "heartbeat encode failed"),
        }
    }
}
