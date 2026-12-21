use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};


use crate::stats::{Health, Refused, Stats, WorkerStats};
use crate::sys::process::{ProcessReport, ProcessSampler};
use crate::sys::telemetry::{Telemetry, TelemetryReport};
use celeiro_storage::Store;
use serde::{Deserialize, Serialize};

/// What a node publishes to `nodes/<node>.json`. Counters are cumulative
/// since `started_ms`; a restart resets them (Prometheus-style).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeReport {
    pub node: String,
    pub celeiro_version: String,
    /// The workerd (npm version) the live generation runs.
    #[serde(default)]
    pub workerd_version: String,
    /// Whether the node takes celeiro's updates itself.
    #[serde(default)]
    pub self_update: bool,
    pub started_ms: u64,
    pub updated_ms: u64,
    /// Seconds between heartbeats, so readers can judge staleness.
    pub interval_s: u64,
    pub generation: u64,
    /// Whether the node should get traffic (what its `/readyz` says).
    pub health: Health,
    pub workers_loaded: u64,
    pub workerd_restarts: u64,
    pub generation_failures: u64,
    pub unrouted_requests: u64,
    pub workers: BTreeMap<String, WorkerStats>,
    /// Deployed workers this node does not serve as deployed: workerd
    /// refused their version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub refused: BTreeMap<String, Refused>,
    /// Invocations and binding calls, from workerd's traces.
    pub telemetry: TelemetryReport,
    pub process: ProcessReport,
    /// OTLP exports to the cluster's collector.
    #[serde(default)]
    pub otlp: OtlpReport,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct OtlpReport {
    /// Whether a collector is set.
    pub enabled: bool,
    pub sent: u64,
    pub failed: u64,
    /// Not sent: too many exports were already on their way.
    pub dropped: u64,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The reports of the nodes that are up: those whose last heartbeat is at
/// most three heartbeats old.
pub async fn fresh_reports(store: &Store) -> anyhow::Result<Vec<NodeReport>> {
    let now = now_ms();
    let mut out = Vec::new();
    for key in store.list("nodes/").await? {
        let Some(raw) = store.get(&key).await? else { continue };
        let Ok(r) = serde_json::from_slice::<NodeReport>(&raw) else { continue };
        if now.saturating_sub(r.updated_ms) <= r.interval_s.max(1) * 3000 {
            out.push(r);
        }
    }
    Ok(out)
}

pub fn node_key(node: &str) -> String {
    format!("nodes/{node}.json")
}

/// Builds this node's [`NodeReport`]: for its heartbeat, and for the
/// metrics it pushes to the cluster's collector.
pub struct Reports {
    node: String,
    started_ms: u64,
    interval: Duration,
    stats: Arc<Stats>,
    telemetry: Arc<Telemetry>,
    exporter: Arc<crate::otlp::Exporter>,
    sampler: std::sync::Mutex<ProcessSampler>,
}

impl Reports {
    pub fn new(
        node: String,
        interval: Duration,
        stats: Arc<Stats>,
        telemetry: Arc<Telemetry>,
        exporter: Arc<crate::otlp::Exporter>,
    ) -> Self {
        Self {
            node,
            started_ms: now_ms(),
            interval,
            stats,
            telemetry,
            exporter,
            sampler: Default::default(),
        }
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    pub fn started_ms(&self) -> u64 {
        self.started_ms
    }

    /// The node now.
    pub fn now(&self) -> NodeReport {
        use std::sync::atomic::Ordering::Relaxed;
        let stats = &self.stats;
        let c = &self.exporter.counts;
        NodeReport {
            node: self.node.clone(),
            celeiro_version: env!("CARGO_PKG_VERSION").to_string(),
            workerd_version: stats.workerd_version(),
            self_update: stats.self_update(),
            started_ms: self.started_ms,
            updated_ms: now_ms(),
            interval_s: self.interval.as_secs(),
            generation: Stats::get(&stats.generation),
            health: stats.health(),
            workers_loaded: Stats::get(&stats.workers_loaded),
            workerd_restarts: Stats::get(&stats.workerd_restarts),
            generation_failures: Stats::get(&stats.generation_failures),
            unrouted_requests: Stats::get(&stats.unrouted),
            workers: stats.workers(),
            refused: stats.refused(),
            telemetry: self.telemetry.report(),
            process: self.sampler.lock().unwrap().sample(),
            otlp: OtlpReport {
                enabled: self.exporter.target().is_some(),
                sent: c.sent.load(Relaxed),
                failed: c.failed.load(Relaxed),
                dropped: c.dropped.load(Relaxed),
            },
        }
    }
}

/// Publishes the node's report to `nodes/<node>.json` every interval.
pub async fn heartbeat(store: Store, reports: Arc<Reports>) -> anyhow::Result<()> {
    let mut tick = tokio::time::interval(reports.interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let report = reports.now();
        match serde_json::to_vec(&report) {
            Ok(json) => {
                if let Err(e) = store.put(&node_key(&report.node), json.into()).await {
                    tracing::warn!(error = %format!("{e:#}"), "heartbeat write failed");
                }
            }
            Err(e) => tracing::warn!(error = %e, "heartbeat encode failed"),
        }
    }
}
