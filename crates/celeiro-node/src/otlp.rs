//! Pushes OpenTelemetry to the collector the cluster's settings name
//! (`cluster/settings.json`).
//!
//! Who sends what, so that nothing arrives twice:
//! - traces and logs: every node forwards the ones its own workerd exports.
//!   A span or a log record is made on one node only, so none is sent twice.
//!   celeiro adds the node to each resource (`service.instance.id`).
//! - metrics of a node (its requests, invocations, CPU, memory...): every
//!   node pushes its own, with `service.instance.id` set to the node, and the
//!   collector or backend sums them. A node that stops pushing drops out of
//!   the sums once its series go stale; a new one starts its counters at 0.
//! - metrics of the cluster (what is deployed, the bucket, which nodes are
//!   up): the same seen from any node, so one node pushes them: the first by
//!   name of those whose heartbeat is fresh and that aren't draining
//!   ([`reporter`]).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bytes::Bytes;
use celeiro_storage::{OtlpSettings, Store};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::metrics::{self, Metrics};
use crate::stats::Health;
use crate::sys::{Reports, now_ms};

/// How often the settings are read again.
const POLL: Duration = Duration::from_secs(15);
/// Concurrent POSTs; past them, exports are dropped (and counted), never queued.
const IN_FLIGHT: usize = 8;

#[derive(Clone)]
pub struct Target {
    pub settings: OtlpSettings,
    headers: reqwest::header::HeaderMap,
}

#[derive(Default)]
pub struct Counts {
    pub sent: AtomicU64,
    pub failed: AtomicU64,
    pub dropped: AtomicU64,
}

pub struct Exporter {
    node: String,
    client: reqwest::Client,
    target: RwLock<Option<Arc<Target>>>,
    slots: Arc<Semaphore>,
    pub counts: Arc<Counts>,
}

impl Exporter {
    pub fn new(node: String) -> Self {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap_or_default();
        Self { node, client, target: RwLock::new(None), slots: Arc::new(Semaphore::new(IN_FLIGHT)), counts: Default::default() }
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    pub fn target(&self) -> Option<Arc<Target>> {
        self.target.read().unwrap().clone()
    }

    /// Forwards one of workerd's exports (`traces` or `logs`, OTLP/JSON)
    /// when the settings ask for it, with this node in each resource.
    pub fn forward(&self, signal: &str, mut body: Value) {
        let Some(t) = self.target() else { return };
        let (on, list) = match signal {
            "traces" => (t.settings.traces, "resourceSpans"),
            "logs" => (t.settings.logs, "resourceLogs"),
            _ => return,
        };
        if !on {
            return;
        }
        if let Some(resources) = body.get_mut(list).and_then(Value::as_array_mut) {
            for r in resources {
                add_resource_attrs(r, &self.node);
            }
        }
        self.post(&t, signal, body);
    }

    /// POSTs `body` to `<endpoint>/v1/<signal>` without waiting for it.
    pub fn post(&self, t: &Target, signal: &str, body: Value) {
        let Ok(permit) = self.slots.clone().try_acquire_owned() else {
            self.counts.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let send = self.request(t, signal, body);
        tokio::spawn(async move {
            let _permit = permit;
            send.await;
        });
    }

    /// POSTs `body` to `<endpoint>/v1/<signal>` and waits for the answer.
    pub async fn send(&self, t: &Target, signal: &str, body: Value) {
        self.request(t, signal, body).await
    }

    fn request(&self, t: &Target, signal: &str, body: Value) -> impl Future<Output = ()> + use<> {
        let req = self
            .client
            .post(format!("{}/v1/{signal}", t.settings.endpoint))
            .headers(t.headers.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(Bytes::from(serde_json::to_vec(&body).unwrap_or_default()));
        let counts = self.counts.clone();
        let signal = signal.to_string();
        async move {
            match req.send().await {
                Ok(r) if r.status().is_success() => {
                    counts.sent.fetch_add(1, Ordering::Relaxed);
                }
                Ok(r) => {
                    if counts.failed.fetch_add(1, Ordering::Relaxed).is_multiple_of(100) {
                        tracing::warn!(%signal, status = %r.status(), "OTLP collector refused an export");
                    }
                }
                Err(e) => {
                    if counts.failed.fetch_add(1, Ordering::Relaxed).is_multiple_of(100) {
                        tracing::warn!(%signal, error = %e, "OTLP export failed");
                    }
                }
            }
        }
    }
}

/// The attributes celeiro adds to a resource workerd exported: which node,
/// running which celeiro. workerd sets `service.name` (the worker).
fn add_resource_attrs(resource_x: &mut Value, node: &str) {
    let r = &mut resource_x["resource"];
    if !r.is_object() {
        *r = json!({});
    }
    let attrs = &mut r["attributes"];
    if !attrs.is_array() {
        *attrs = json!([]);
    }
    let a = attrs.as_array_mut().expect("an array");
    for (k, v) in [("service.instance.id", node), ("service.namespace", "celeiro"), ("celeiro.node", node), ("celeiro.version", env!("CARGO_PKG_VERSION"))] {
        if !a.iter().any(|x| x["key"] == k) {
            a.push(json!({ "key": k, "value": { "stringValue": v } }));
        }
    }
}

/// Keeps `exporter` on the settings in the bucket.
pub async fn watch(store: Store, exporter: Arc<Exporter>) -> anyhow::Result<()> {
    let mut last: Option<(OtlpSettings, BTreeMap<String, String>)> = None;
    loop {
        match load(&store).await {
            Ok(now) => {
                if now != last {
                    let target = now.as_ref().and_then(|(s, h)| match headers(h) {
                        Ok(headers) => Some(Arc::new(Target { settings: s.clone(), headers })),
                        Err(e) => {
                            tracing::error!(error = %e, "OTLP headers unusable: not exporting");
                            None
                        }
                    });
                    match &target {
                        Some(t) => tracing::info!(endpoint = %t.settings.endpoint, traces = t.settings.traces, logs = t.settings.logs, metrics = t.settings.metrics, "exporting OpenTelemetry"),
                        None if last.is_some() => tracing::info!("no longer exporting OpenTelemetry"),
                        None => {}
                    }
                    *exporter.target.write().unwrap() = target;
                    last = now;
                }
            }
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "reading the cluster settings failed"),
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn load(store: &Store) -> anyhow::Result<Option<(OtlpSettings, BTreeMap<String, String>)>> {
    let Some(o) = store.cluster_settings().await?.otlp else {
        return Ok(None);
    };
    let h = if o.headers.is_empty() { BTreeMap::new() } else { store.otlp_headers().await? };
    Ok(Some((o, h)))
}

fn headers(h: &BTreeMap<String, String>) -> anyhow::Result<reqwest::header::HeaderMap> {
    let mut out = reqwest::header::HeaderMap::new();
    for (k, v) in h {
        out.insert(reqwest::header::HeaderName::from_bytes(k.as_bytes())?, reqwest::header::HeaderValue::from_str(v)?);
    }
    Ok(out)
}

/// The node that pushes the cluster's metrics: the first by name of the
/// fresh heartbeats of nodes not draining. Every node computes the same one
/// from the same heartbeats; while one hands over to another, both may push
/// for a heartbeat or two.
pub async fn reporter(store: &Store) -> anyhow::Result<Option<String>> {
    Ok(crate::sys::fresh_reports(store)
        .await?
        .into_iter()
        .filter(|r| r.health != Health::Draining)
        .map(|r| r.node)
        .min())
}

/// Pushes celeiro's metrics as OTLP/JSON: this node's ([`metrics::node`])
/// every interval, and once more as it stops ([`push_last`]); the cluster's
/// ([`metrics::cluster`]), without an instance, while this node is the
/// [`reporter`]. Each point carries its `startTimeUnixNano`, and
/// `celeiro_node_up` from the reporter says which nodes are gone.
pub async fn push(store: Store, exporter: Arc<Exporter>, reports: Arc<Reports>) -> anyhow::Result<()> {
    loop {
        let interval = exporter
            .target()
            .map(|t| t.settings.metrics_interval_s)
            .unwrap_or(30);
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let Some(t) = exporter.target().filter(|t| t.settings.metrics) else {
            continue;
        };
        if let Some(body) = node_body(&store, &reports).await {
            exporter.post(&t, "metrics", body);
        }
        match reporter(&store).await {
            Ok(Some(r)) if r == reports.node() => cluster(&store, &exporter, &t).await,
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "choosing the metrics reporter failed"),
        }
    }
}

/// The node's series once more, as it stops, so that what it counted since
/// its last push isn't lost.
pub async fn push_last(store: &Store, exporter: &Exporter, reports: &Reports) {
    let Some(t) = exporter.target().filter(|t| t.settings.metrics) else {
        return;
    };
    if let Some(body) = node_body(store, reports).await {
        exporter.send(&t, "metrics", body).await;
    }
}

async fn node_body(store: &Store, reports: &Reports) -> Option<Value> {
    let user = match metrics::user_workers(store).await {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "listing workers for metrics failed");
            return None;
        }
    };
    let m = metrics::node(&reports.now(), &user);
    let start = reports.started_ms() as u128 * 1_000_000;
    let node = reports.node();
    Some(body(&m, start, &[("service.instance.id", node), ("celeiro.node", node)]))
}

async fn cluster(store: &Store, exporter: &Exporter, t: &Target) {
    match metrics::cluster(store).await {
        Ok(m) => exporter.post(t, "metrics", body(&m, 0, &[])),
        Err(e) => tracing::warn!(error = %format!("{e:#}"), "rendering the cluster's metrics failed"),
    }
}

fn body(m: &Metrics, start_ns: u128, resource: &[(&str, &str)]) -> Value {
    let now = now_ms() as u128 * 1_000_000;
    let mut attrs = vec![
        json!({ "key": "service.name", "value": { "stringValue": "celeiro" } }),
        json!({ "key": "service.version", "value": { "stringValue": env!("CARGO_PKG_VERSION") } }),
    ];
    attrs.extend(resource.iter().map(|(k, v)| json!({ "key": k, "value": { "stringValue": v } })));
    json!({ "resourceMetrics": [{
        "resource": { "attributes": attrs },
        "scopeMetrics": [{ "scope": { "name": "celeiro" }, "metrics": m.to_otlp(now, start_ns) }]
    }] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_the_node() {
        let mut r = json!({ "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "demo" } }] }, "scopeSpans": [] });
        add_resource_attrs(&mut r, "n1");
        let a = r["resource"]["attributes"].as_array().unwrap();
        assert_eq!(a.len(), 5);
        assert!(a.iter().any(|x| x["key"] == "service.instance.id" && x["value"]["stringValue"] == "n1"));
        let mut bare = json!({});
        add_resource_attrs(&mut bare, "n1");
        assert_eq!(bare["resource"]["attributes"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn resource() {
        let v = body(&Metrics::default(), 0, &[("service.instance.id", "n1")]);
        let a = v["resourceMetrics"][0]["resource"]["attributes"].as_array().unwrap();
        assert!(a.iter().any(|x| x["key"] == "service.instance.id" && x["value"]["stringValue"] == "n1"));
        assert_eq!(v["resourceMetrics"][0]["scopeMetrics"][0]["metrics"], json!([]));
    }
}
