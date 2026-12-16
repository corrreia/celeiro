//! Each node's health, process and router series, from its heartbeat.

use super::*;

pub(super) fn node_health(m: &mut Metrics, n: &NodeReport, node: &Labels) {
    m.add(
        "celeiro_node_info",
        "gauge",
        "Node build information.",
        &with(node, &[("version", &n.celeiro_version)]),
        1.0,
    );
    m.add(
        "celeiro_node_serving",
        "gauge",
        "1 if the node asks for traffic (its /readyz answers 200).",
        node,
        f(n.health.serving()),
    );
    for h in [
        Health::Starting,
        Health::Ready,
        Health::Empty,
        Health::Unavailable,
        Health::Draining,
    ] {
        let state = serde_json::to_value(h)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        m.add("celeiro_node_health", "gauge", "The node's state: starting, ready, empty (nothing deployed), unavailable (no workerd answers) or draining.", &with(node, &[("state", &state)]), f(n.health == h));
    }
    m.add(
        "celeiro_node_start_time_seconds",
        "gauge",
        "When the node process started.",
        node,
        n.started_ms as f64 / 1000.0,
    );
    m.add(
        "celeiro_node_generation",
        "gauge",
        "Current workerd generation on the node.",
        node,
        n.generation as f64,
    );
    m.add(
        "celeiro_node_workers_loaded",
        "gauge",
        "Workers loaded in the node's workerd.",
        node,
        n.workers_loaded as f64,
    );
    m.add(
        "celeiro_node_workers_refused",
        "gauge",
        "Deployed workers whose version workerd refused to start on the node.",
        node,
        n.refused.len() as f64,
    );
    m.add(
        "celeiro_workerd_restarts_total",
        "counter",
        "workerd crashes the node recovered from.",
        node,
        n.workerd_restarts as f64,
    );
    m.add(
        "celeiro_generation_failures_total",
        "counter",
        "Generations that failed to start.",
        node,
        n.generation_failures as f64,
    );
    m.add(
        "celeiro_unrouted_requests_total",
        "counter",
        "Requests for a host no worker claims.",
        node,
        n.unrouted_requests as f64,
    );

    let p = &n.process;
    let (cpu, rss) = (
        "celeiro_process_cpu_seconds_total",
        "celeiro_process_resident_memory_bytes",
    );
    let cpu_help = "CPU seconds used by celeiro and by its workerd processes.";
    let rss_help = "Resident memory of celeiro and of its workerd processes.";
    m.add(
        cpu,
        "counter",
        cpu_help,
        &with(node, &[("process", "celeiro")]),
        p.celeiro_cpu_s,
    );
    m.add(
        cpu,
        "counter",
        cpu_help,
        &with(node, &[("process", "workerd")]),
        p.workerd_cpu_s,
    );
    m.add(
        rss,
        "gauge",
        rss_help,
        &with(node, &[("process", "celeiro")]),
        p.celeiro_rss_bytes as f64,
    );
    m.add(
        rss,
        "gauge",
        rss_help,
        &with(node, &[("process", "workerd")]),
        p.workerd_rss_bytes as f64,
    );
    m.add(
        "celeiro_workerd_processes",
        "gauge",
        "Running workerd processes (two while a generation swaps).",
        node,
        p.workerd_processes as f64,
    );
}

/// The router's counts for all workers together.
pub(super) fn router_stats(m: &mut Metrics, n: &NodeReport, node: &Labels) {
    let mut codes = [0u64; 5];
    let (mut count, mut ms, mut upstream) = (0u64, 0f64, 0u64);
    let mut buckets: Vec<u64> = Vec::new();
    for s in n.workers.values() {
        for (i, c) in s.status.iter().enumerate() {
            codes[i] += c;
        }
        count += s.requests;
        ms += s.latency_sum_ms;
        upstream += s.upstream_errors;
        add_buckets(&mut buckets, &s.latency_buckets);
    }
    for (i, c) in codes.iter().enumerate() {
        m.add(
            "celeiro_requests_total",
            "counter",
            "Requests to all workers, by response class.",
            &with(node, &[("code", CODE_CLASSES[i])]),
            *c as f64,
        );
    }
    m.add(
        "celeiro_upstream_errors_total",
        "counter",
        "Requests the router could not deliver to workerd.",
        node,
        upstream as f64,
    );
    m.histogram(
        "celeiro_request_duration_seconds",
        "Time to response headers, router to workerd and back, all workers.",
        node,
        &buckets,
        ms,
        count,
    );
}
