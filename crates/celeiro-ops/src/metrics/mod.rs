//! The series celeiro pushes to the cluster's OTLP collector ([`crate::otlp`]),
//! in two sets so that none arrives twice:
//!
//! - [`node`]: what happened on one node (its requests, workerd's
//!   invocations and binding calls, CPU, memory, generations). Every node
//!   pushes its own; the collector or backend sums them.
//! - [`cluster`]: what is the same seen from any node (what is deployed, the
//!   bucket, which nodes are up). One node pushes it.
//!
//! Labels are `node` and small fixed sets (op, handler, code, access, ...),
//! never a worker, database, bucket or class: series stay few however much is
//! deployed. The heartbeats keep the detail per worker and binding, for a
//! metrics Worker of your own (`env.SYS.nodes.list()`).
//!
//! Families:
//!   cluster    celeiro_resources, celeiro_resource_storage_bytes (what is deployed)
//!   nodes      celeiro_node_*, celeiro_process_*
//!   requests   celeiro_requests_total, celeiro_request_duration_seconds (the router)
//!   workerd    celeiro_invocations_*, celeiro_kv_operations_*, celeiro_r2_*,
//!              celeiro_d1_*, celeiro_queue_*, celeiro_cron_runs_*, celeiro_do_*,
//!              celeiro_subrequests_* (workerd's traces, counted by each node)
//!   storage    celeiro_storage_* (the bucket)

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use celeiro_router::{Health, LATENCY_BUCKETS_MS, add_buckets};
use celeiro_storage::{Store, WorkerManifest, queue_names};
use celeiro_sys::telemetry::Series;
use celeiro_sys::{NodeReport, now_ms};
use serde_json::Value;

mod exposition;
mod node;
mod traces;

pub use exposition::Metrics;
use exposition::*;
use node::*;
use traces::*;

const CODE_CLASSES: [&str; 5] = ["1xx", "2xx", "3xx", "4xx", "5xx"];
/// Nodes silent for longer than this are no longer reported.
const FORGET_AFTER_MS: u64 = 60 * 60 * 1000;

type Labels = Vec<(&'static str, String)>;

/// One node's series, from its report. `user` are the deployed workers'
/// names, to tell their invocations from celeiro's own services'.
pub fn node(n: &NodeReport, user: &HashSet<String>) -> Metrics {
    let mut m = Metrics::default();
    let node = vec![("node", n.node.clone())];
    node_health(&mut m, n, &node);
    router_stats(&mut m, n, &node);
    traces(&mut m, n, &node, user);
    m
}

/// The deployed workers' names.
pub async fn user_workers(store: &Store) -> Result<HashSet<String>> {
    Ok(store
        .list("workers/")
        .await?
        .iter()
        .filter_map(|k| k.strip_prefix("workers/")?.strip_suffix("/manifest.json"))
        .filter(|n| !n.contains('/'))
        .map(String::from)
        .collect())
}

/// The cluster's series: what is deployed, the bucket, and every node's
/// heartbeat (a node that stopped pushing still shows here, as down).
pub async fn cluster(store: &Store) -> Result<Metrics> {
    let (keys, workers, inv) = tokio::join!(
        store.list("nodes/"),
        store.list_workers(),
        celeiro_sys::inventory::get(store)
    );
    let (keys, workers) = (keys?, workers?);
    if let Err(e) = &inv {
        tracing::info!(error = %format!("{e:#}"), "metrics without the bucket inventory");
    }
    let mut m = Metrics::default();
    deployed(&mut m, &workers, inv.as_ref().ok());
    m.add(
        "celeiro_inventory_up",
        "gauge",
        "1 if the bucket inventory could be read.",
        &[],
        f(inv.is_ok()),
    );
    if let Ok(inv) = &inv {
        storage(&mut m, inv);
    }

    let reads = futures::future::join_all(keys.iter().map(|k| store.get(k))).await;
    let now = now_ms();
    for raw in reads.into_iter().flatten().flatten() {
        let Ok(n) = serde_json::from_slice::<NodeReport>(&raw) else {
            continue;
        };
        let age_ms = now.saturating_sub(n.updated_ms);
        if age_ms > FORGET_AFTER_MS {
            continue;
        }
        // Three missed heartbeats.
        let stale = age_ms > n.interval_s.max(1) * 3000;
        let node = vec![("node", n.node.clone())];
        m.add(
            "celeiro_node_up",
            "gauge",
            "1 if the node's heartbeat is fresh.",
            &node,
            f(!stale),
        );
        m.add(
            "celeiro_node_heartbeat_age_seconds",
            "gauge",
            "Seconds since the node's last heartbeat.",
            &node,
            age_ms as f64 / 1000.0,
        );
    }
    Ok(m)
}

fn deployed(m: &mut Metrics, workers: &[WorkerManifest], inv: Option<&Value>) {
    let mut kinds: Vec<(&str, BTreeSet<String>)> = [
        "worker",
        "d1",
        "kv",
        "r2",
        "queue",
        "cron",
        "do_class",
        "workflow",
        "ratelimit",
    ]
    .into_iter()
    .map(|k| (k, BTreeSet::new()))
    .collect();
    let mut put = |kind: &str, v: String| {
        if let Some((_, set)) = kinds.iter_mut().find(|(k, _)| *k == kind) {
            set.insert(v);
        }
    };
    for w in workers {
        put("worker", w.name.clone());
        w.d1_databases
            .iter()
            .for_each(|b| put("d1", b.database.clone()));
        w.kv_namespaces
            .iter()
            .for_each(|b| put("kv", b.namespace.clone()));
        w.r2_buckets
            .iter()
            .for_each(|b| put("r2", b.bucket.clone()));
        w.crons
            .iter()
            .for_each(|c| put("cron", format!("{} {c}", w.name)));
        for b in &w.durable_objects {
            put(
                "do_class",
                format!("{}.{}", b.worker.as_deref().unwrap_or(&w.name), b.class),
            );
        }
        for c in &w.classes {
            put("do_class", format!("{}.{}", w.name, c.class));
        }
        w.workflows
            .iter()
            .for_each(|b| put("workflow", b.name.clone()));
        w.ratelimits
            .iter()
            .for_each(|b| put("ratelimit", b.namespace.clone()));
    }
    for q in queue_names(workers) {
        put("queue", q.to_string());
    }
    for (kind, set) in &kinds {
        m.add("celeiro_resources", "gauge", "Deployed workers, D1 databases, KV namespaces, R2 buckets, queues, cron triggers, Durable Object classes, Workflows and rate limit namespaces.", &[("kind", kind.to_string())], set.len() as f64);
    }
    let Some(inv) = inv else { return };
    // What each kind holds in the bucket, summed over its databases, buckets, classes...
    let sum = |list: &str, field: &str| -> f64 {
        inv[list]
            .as_array()
            .map(|a| a.iter().map(|x| x[field].as_f64().unwrap_or(0.0)).sum())
            .unwrap_or(0.0)
    };
    for (kind, list) in [
        ("d1", "d1"),
        ("kv", "kv"),
        ("queue", "queues"),
        ("r2", "r2"),
        ("do_class", "classes"),
        ("workflow", "workflows"),
    ] {
        m.add("celeiro_resource_storage_bytes", "gauge", "Bucket bytes held by each kind of resource (D1 and KV snapshots and logs, queue backlogs, R2 objects, Durable Object and Workflow state).", &[("kind", kind.to_string())], sum(list, "bytes"));
    }
    m.add(
        "celeiro_r2_objects",
        "gauge",
        "Objects in all R2 buckets.",
        &[],
        sum("r2", "objects"),
    );
    m.add(
        "celeiro_do_objects",
        "gauge",
        "Durable Objects of user classes with storage in the bucket.",
        &[],
        sum("classes", "durable_objects"),
    );
    m.add("celeiro_workflow_instances", "gauge", "Workflow instances with storage in the bucket (finished ones stay until their retention ends).", &[], sum("workflows", "durable_objects"));
    m.add(
        "celeiro_queue_shards",
        "gauge",
        "Queue shards that hold state.",
        &[],
        sum("queues", "durable_objects"),
    );
}

fn storage(m: &mut Metrics, inv: &Value) {
    if let Some(areas) = inv["areas"].as_object() {
        for (area, u) in areas {
            let l = [("area", area.clone())];
            m.add("celeiro_storage_bytes", "gauge", "Bucket bytes by area: workers, durable_objects, r2, kv_blobs, cluster, celeiro, other.", &l, u["bytes"].as_f64().unwrap_or(0.0));
            m.add(
                "celeiro_storage_objects",
                "gauge",
                "Bucket objects by area.",
                &l,
                u["objects"].as_f64().unwrap_or(0.0),
            );
        }
    }
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    m.add(
        "celeiro_storage_orphaned_bytes",
        "gauge",
        "Durable Object storage no deployed binding explains (deleted workers, old classes).",
        &[],
        n(&inv["orphaned"]["bytes"]),
    );
    m.add(
        "celeiro_storage_orphaned_objects",
        "gauge",
        "Bucket objects of orphaned Durable Object storage.",
        &[],
        n(&inv["orphaned"]["objects"]),
    );
    m.add(
        "celeiro_inventory_scan_seconds",
        "gauge",
        "How long the last bucket listing took.",
        &[],
        n(&inv["took_ms"]) / 1000.0,
    );
    let age = now_ms() as f64 - n(&inv["scanned_ms"]);
    m.add(
        "celeiro_inventory_age_seconds",
        "gauge",
        "Age of the bucket listing these storage figures come from.",
        &[],
        age / 1000.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_stay_together() {
        let mut m = Metrics::default();
        let a = vec![("node", "a".to_string())];
        let b = vec![("node", "b".to_string())];
        m.add("x_total", "counter", "X.", &a, 1.0);
        m.add("y", "gauge", "Y.", &a, 2.5);
        m.add("x_total", "counter", "X.", &b, f64::NAN);
        m.histogram("d", "D.", &a, &[1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3], 1500.0, 3);
        let out = m.to_otlp(7, 5);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["name"], "x");
        let x = &out[0]["sum"]["dataPoints"];
        assert_eq!(x[0]["asDouble"], 1.0);
        assert_eq!(x[0]["startTimeUnixNano"], "5");
        assert_eq!(x[0]["attributes"][0]["value"]["stringValue"], "a");
        assert_eq!(x[1]["asDouble"], 0.0);
        assert_eq!(out[1]["gauge"]["dataPoints"][0]["asDouble"], 2.5);
        let h = &out[2]["histogram"]["dataPoints"][0];
        assert_eq!(h["sum"], 1.5);
        assert_eq!(h["count"], "3");
        let counts: Vec<&str> = h["bucketCounts"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
        assert_eq!(counts.len(), h["explicitBounds"].as_array().unwrap().len() + 1);
        assert_eq!(counts[0], "1");
        assert_eq!(counts[1], "1");
        assert_eq!(counts.iter().map(|c| c.parse::<u64>().unwrap()).sum::<u64>(), 3);
    }

    #[test]
    fn access_classes() {
        assert_eq!(access("kv", "getWithMetadata"), "read");
        assert_eq!(access("r2", "PutObject"), "write");
        assert_eq!(access("do", "sync"), "other");
    }
}
