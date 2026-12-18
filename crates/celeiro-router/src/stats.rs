//! Per-node counters: requests per worker (by status class, with a latency
//! histogram) and runtime gauges. Cumulative since the process started; a
//! snapshot is published to S3 by the heartbeat.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Upper bounds of the latency buckets, in milliseconds (time to response headers).
pub const LATENCY_BUCKETS_MS: [u64; 10] = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 10000];

/// Counts a latency of `ms` into cumulative `buckets` of
/// [`LATENCY_BUCKETS_MS`], whose last entry is +Inf.
pub fn observe_latency(buckets: &mut [u64], ms: f64) {
    for (b, le) in buckets.iter_mut().zip(LATENCY_BUCKETS_MS) {
        if ms <= le as f64 {
            *b += 1;
        }
    }
    if let Some(inf) = buckets.last_mut() {
        *inf += 1;
    }
}

/// Adds `from`'s bucket counts to `into`, growing it to fit.
pub fn add_buckets(into: &mut Vec<u64>, from: &[u64]) {
    if into.len() < from.len() {
        into.resize(from.len(), 0);
    }
    for (t, c) in into.iter_mut().zip(from) {
        *t += c;
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkerStats {
    pub requests: u64,
    /// Responses by status class: index 0 = 1xx … 4 = 5xx.
    pub status: [u64; 5],
    /// Requests the router could not deliver (workerd unreachable → 502).
    pub upstream_errors: u64,
    /// Cumulative counts per bucket of [`LATENCY_BUCKETS_MS`]; the last entry is +Inf.
    pub latency_buckets: [u64; LATENCY_BUCKETS_MS.len() + 1],
    pub latency_sum_ms: f64,
}

impl WorkerStats {
    fn record(&mut self, status: u16, took: Duration, upstream_error: bool) {
        self.requests += 1;
        if let Some(c) = (status / 100).checked_sub(1).filter(|c| *c < 5) {
            self.status[c as usize] += 1;
        }
        self.upstream_errors += u64::from(upstream_error);
        let ms = took.as_secs_f64() * 1000.0;
        self.latency_sum_ms += ms;
        observe_latency(&mut self.latency_buckets, ms);
    }
}

#[derive(Debug, Default)]
pub struct Stats {
    workers: Mutex<BTreeMap<String, WorkerStats>>,
    /// Requests whose Host matched no worker.
    pub unrouted: AtomicU64,
    pub generation: AtomicU64,
    pub workerd_restarts: AtomicU64,
    pub workers_loaded: AtomicU64,
    pub generation_failures: AtomicU64,
    /// Workers in the bucket at the last poll, loaded or not.
    pub workers_deployed: AtomicU64,
    /// Cluster port of the live workerd; 0 while there is none.
    pub live_port: AtomicU64,
    /// This node's [`Health`], as a number.
    pub health: AtomicU64,
    /// Deployed workers the live generation does not serve as deployed.
    refused: Mutex<BTreeMap<String, Refused>>,
    /// The workerd version the live generation runs.
    workerd_version: Mutex<String>,
    /// Whether this node takes celeiro's updates itself (CELEIRO_INSTALL_DIR).
    self_update: std::sync::atomic::AtomicBool,
}

/// A deployed worker version the node does not serve: workerd refused to
/// start it, or it needs a worker that is not served.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Refused {
    /// The version deployed.
    pub version: String,
    /// What workerd said, or which worker it needs.
    pub error: String,
    /// The version served instead: the one the node served before, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving: Option<String>,
}

/// Whether this node should get traffic, as `/readyz` and the heartbeat say it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// The first generation is not decided yet.
    #[default]
    Starting,
    /// workerd serves and holds its cluster lease.
    Ready,
    /// Nothing is deployed, so there is nothing to serve, and nothing wrong.
    Empty,
    /// Workers are deployed but no workerd answers: it crashed, lost its
    /// lease, or its generation failed to start.
    Unavailable,
    /// The node is stopping and asks to get no new traffic.
    Draining,
}

impl Health {
    const ALL: [Health; 5] = [
        Health::Starting,
        Health::Ready,
        Health::Empty,
        Health::Unavailable,
        Health::Draining,
    ];

    /// Whether a load balancer should send this node requests.
    pub fn serving(self) -> bool {
        matches!(self, Health::Ready | Health::Empty)
    }
}

impl Stats {
    pub fn record(&self, worker: &str, status: u16, took: Duration, upstream_error: bool) {
        let mut w = self.workers.lock().unwrap();
        match w.get_mut(worker) {
            Some(s) => s.record(status, took, upstream_error),
            None => w
                .entry(worker.to_string())
                .or_default()
                .record(status, took, upstream_error),
        }
    }

    pub fn workers(&self) -> BTreeMap<String, WorkerStats> {
        self.workers.lock().unwrap().clone()
    }

    /// The deployed workers the node does not serve as deployed, by name.
    pub fn refused(&self) -> BTreeMap<String, Refused> {
        self.refused.lock().unwrap().clone()
    }

    pub fn set_refused(&self, refused: BTreeMap<String, Refused>) {
        *self.refused.lock().unwrap() = refused;
    }

    pub fn workerd_version(&self) -> String {
        self.workerd_version.lock().unwrap().clone()
    }

    pub fn set_workerd_version(&self, v: &str) {
        *self.workerd_version.lock().unwrap() = v.to_string();
    }

    pub fn self_update(&self) -> bool {
        self.self_update.load(Ordering::Relaxed)
    }

    pub fn set_self_update(&self, v: bool) {
        self.self_update.store(v, Ordering::Relaxed);
    }

    pub fn get(a: &AtomicU64) -> u64 {
        a.load(Ordering::Relaxed)
    }

    pub fn health(&self) -> Health {
        Health::ALL
            .get(Self::get(&self.health) as usize)
            .copied()
            .unwrap_or_default()
    }

    pub fn set_health(&self, h: Health) {
        let i = Health::ALL.iter().position(|x| *x == h).unwrap_or(0);
        self.health.store(i as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_classes_and_buckets() {
        let s = Stats::default();
        s.record("a", 200, Duration::from_millis(3), false);
        s.record("a", 503, Duration::from_millis(300), false);
        s.record("a", 502, Duration::from_secs(20), true);
        let w = &s.workers()["a"];
        assert_eq!(w.requests, 3);
        assert_eq!(w.status, [0, 1, 0, 0, 2]);
        assert_eq!(w.upstream_errors, 1);
        assert_eq!(w.latency_buckets[0], 1); // <=5ms
        assert_eq!(w.latency_buckets[6], 2); // <=500ms
        assert_eq!(w.latency_buckets[10], 3); // +Inf
    }
}
