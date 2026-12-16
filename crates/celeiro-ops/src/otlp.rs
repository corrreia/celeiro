//! Pushes celeiro's metrics to the cluster's OTLP collector, as OTLP/JSON:
//!
//! - every node its own ([`metrics::node`]), every interval and once more
//!   as it stops, with `service.instance.id` set to the node;
//! - one node, the reporter ([`celeiro_sys::otlp::reporter`]), the
//!   cluster's as well ([`metrics::cluster`]), without an instance.
//!
//! So nothing arrives twice: sum the nodes' series in the collector or the
//! backend. Nodes come and go freely: a new one starts its counters at 0
//! (each point carries its `startTimeUnixNano`), one that stops drops out of
//! the sums once its series go stale, and `celeiro_node_up` from the
//! reporter says which are gone.

use std::sync::Arc;
use std::time::Duration;

use celeiro_storage::Store;
use celeiro_sys::Reports;
use celeiro_sys::otlp::{Exporter, Target, reporter};
use serde_json::{Value, json};

use crate::metrics::{self, Metrics};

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
    let now = celeiro_sys::now_ms() as u128 * 1_000_000;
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
    fn resource() {
        let v = body(&Metrics::default(), 0, &[("service.instance.id", "n1")]);
        let a = v["resourceMetrics"][0]["resource"]["attributes"].as_array().unwrap();
        assert!(a.iter().any(|x| x["key"] == "service.instance.id" && x["value"]["stringValue"] == "n1"));
        assert_eq!(v["resourceMetrics"][0]["scopeMetrics"][0]["metrics"], json!([]));
    }
}
