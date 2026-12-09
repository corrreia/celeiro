//! `/metrics`: the whole cluster in Prometheus text, the same on every node.
//!
//! Built from what is in the bucket, not from the node that answers: every
//! node's heartbeat (`nodes/<node>.json`), the manifests and the shared
//! inventory. So scrape one address (the load balancer), not every node, or
//! each series comes once per node.
//!
//! Labels are `node` and small fixed sets (op, handler, code, access, ...),
//! never a worker, database, bucket or class: series stay few however much is
//! deployed. The heartbeats keep the detail per worker and binding, for a
//! metrics Worker of your own (`env.SYS.nodes.list()`).
//!
//! Families:
//!   cluster    celeiro_resources, celeiro_resource_storage_bytes (what is deployed)
//!   nodes      celeiro_node_*, celeiro_process_*, celeiro_machine_*
//!   requests   celeiro_requests_total, celeiro_request_duration_seconds (the router)
//!   workerd    celeiro_invocations_*, celeiro_kv_operations_*, celeiro_r2_*,
//!              celeiro_d1_*, celeiro_queue_*, celeiro_cron_runs_*, celeiro_do_*,
//!              celeiro_subrequests_* (workerd's traces, counted by each node)
//!   storage    celeiro_storage_* (the bucket)

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::Result;
use celeiro_router::{Health, LATENCY_BUCKETS_MS};
use celeiro_storage::{Store, WorkerManifest};
use celeiro_sys::telemetry::Series;
use celeiro_sys::{NodeReport, now_ms};
use serde_json::Value;
use tokio::sync::Mutex;

const CODE_CLASSES: [&str; 5] = ["1xx", "2xx", "3xx", "4xx", "5xx"];
/// Nodes silent for longer than this disappear from the output entirely.
const FORGET_AFTER_MS: u64 = 60 * 60 * 1000;
/// Scrapes this close together share one reading of the bucket.
const CACHE: Duration = Duration::from_secs(5);

type Labels = Vec<(&'static str, String)>;

/// The exposition, rendered at most once per [`CACHE`] whatever the number
/// of scrapers.
pub async fn get(store: &Store) -> Result<String> {
    static LAST: Mutex<Option<(Instant, String)>> = Mutex::const_new(None);
    let mut last = LAST.lock().await;
    if let Some((at, text)) = last.as_ref()
        && at.elapsed() < CACHE
    {
        return Ok(text.clone());
    }
    let text = render(store).await?;
    *last = Some((Instant::now(), text.clone()));
    Ok(text)
}

struct Node {
    report: NodeReport,
    age_ms: u64,
    stale: bool,
}

async fn nodes(store: &Store) -> Result<Vec<Node>> {
    let keys = store.list("nodes/").await?;
    let reads = futures::future::join_all(keys.iter().map(|k| store.get(k))).await;
    let now = now_ms();
    let mut out = Vec::new();
    for raw in reads.into_iter().flatten().flatten() {
        let Ok(report) = serde_json::from_slice::<NodeReport>(&raw) else {
            continue;
        };
        let age_ms = now.saturating_sub(report.updated_ms);
        // Three missed heartbeats.
        let stale = age_ms > report.interval_s.max(1) * 3000;
        out.push(Node {
            report,
            age_ms,
            stale,
        });
    }
    Ok(out)
}

async fn render(store: &Store) -> Result<String> {
    let started = Instant::now();
    let (nodes, workers, inv) = tokio::join!(
        nodes(store),
        store.list_workers(),
        celeiro_sys::inventory::get(store)
    );
    let (nodes, workers) = (nodes?, workers?);
    if let Err(e) = &inv {
        tracing::info!(error = %format!("{e:#}"), "metrics without the bucket inventory");
    }
    let mut m = Exposition::default();
    let user: HashSet<&str> = workers.iter().map(|w| w.name.as_str()).collect();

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

    for n in &nodes {
        if n.age_ms > FORGET_AFTER_MS {
            continue;
        }
        let node = vec![("node", n.report.node.clone())];
        m.add(
            "celeiro_node_up",
            "gauge",
            "1 if the node's heartbeat is fresh.",
            &node,
            f(!n.stale),
        );
        m.add(
            "celeiro_node_heartbeat_age_seconds",
            "gauge",
            "Seconds since the node's last heartbeat.",
            &node,
            n.age_ms as f64 / 1000.0,
        );
        // A stale node's counters would be frozen, not real: leave them out so
        // they go stale in Prometheus too.
        if n.stale {
            continue;
        }
        node_health(&mut m, &n.report, &node);
        router_stats(&mut m, &n.report, &node);
        traces(&mut m, &n.report, &node, &user);
    }
    m.add(
        "celeiro_metrics_render_seconds",
        "gauge",
        "Time the answering node took to build this exposition.",
        &[],
        started.elapsed().as_secs_f64(),
    );
    Ok(m.to_string())
}

fn f(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

fn with(base: &Labels, more: &[(&'static str, &str)]) -> Labels {
    let mut l = base.clone();
    l.extend(more.iter().map(|(k, v)| (*k, v.to_string())));
    l
}

fn esc(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn labels(l: &[(&str, String)]) -> String {
    let inner: Vec<String> = l
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", esc(v)))
        .collect();
    format!("{{{}}}", inner.join(","))
}

fn num(v: f64) -> String {
    if v.is_finite() {
        v.to_string()
    } else {
        "0".into()
    }
}

#[derive(Default)]
struct Family {
    kind: &'static str,
    help: String,
    lines: Vec<String>,
}

/// Lines of one family stay together, whatever order they come in.
#[derive(Default)]
struct Exposition {
    order: Vec<String>,
    families: HashMap<String, Family>,
}

impl Exposition {
    fn add(
        &mut self,
        name: &str,
        kind: &'static str,
        help: &str,
        l: &[(&str, String)],
        value: f64,
    ) {
        self.raw(
            name,
            kind,
            help,
            format!("{name}{} {}", labels(l), num(value)),
        );
    }

    fn raw(&mut self, family: &str, kind: &'static str, help: &str, line: String) {
        let fam = self.families.entry(family.to_string()).or_insert_with(|| {
            self.order.push(family.to_string());
            Family {
                kind,
                help: help.to_string(),
                lines: Vec::new(),
            }
        });
        fam.lines.push(line);
    }

    /// A histogram from cumulative bucket counts (the last is +Inf) and a sum in ms.
    fn histogram(
        &mut self,
        name: &str,
        help: &str,
        l: &Labels,
        buckets: &[u64],
        sum_ms: f64,
        count: u64,
    ) {
        if buckets.is_empty() {
            return;
        }
        for (i, c) in buckets.iter().enumerate() {
            let le = match LATENCY_BUCKETS_MS.get(i) {
                Some(ms) => num(*ms as f64 / 1000.0),
                None => "+Inf".into(),
            };
            let line = format!("{name}_bucket{} {c}", labels(&with(l, &[("le", &le)])));
            self.raw(name, "histogram", help, line);
        }
        self.raw(
            name,
            "histogram",
            help,
            format!("{name}_sum{} {}", labels(l), num(sum_ms / 1000.0)),
        );
        self.raw(
            name,
            "histogram",
            help,
            format!("{name}_count{} {count}", labels(l)),
        );
    }
}

impl std::fmt::Display for Exposition {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for name in &self.order {
            let fam = &self.families[name];
            writeln!(out, "# HELP {name} {}", fam.help)?;
            writeln!(out, "# TYPE {name} {}", fam.kind)?;
            for l in &fam.lines {
                writeln!(out, "{l}")?;
            }
        }
        Ok(())
    }
}

/// Sums series that share labels once the detailed ones are dropped.
#[derive(Default)]
struct Totals {
    series: BTreeMap<(&'static str, String), (Labels, Series)>,
}

impl Totals {
    fn add(&mut self, key: &'static str, l: Labels, s: &Series) {
        let (_, t) = self
            .series
            .entry((key, labels(&l)))
            .or_insert_with(|| (l, Series::default()));
        t.n += s.n;
        t.err += s.err;
        t.ms += s.ms;
        if t.b.len() < s.b.len() {
            t.b.resize(s.b.len(), 0);
        }
        for (i, c) in s.b.iter().enumerate() {
            t.b[i] += c;
        }
        for (k, v) in &s.x {
            *t.x.entry(k.clone()).or_default() += v;
        }
    }

    fn of(&self, key: &'static str) -> impl Iterator<Item = &(Labels, Series)> {
        self.series
            .iter()
            .filter(move |((k, _), _)| *k == key)
            .map(|(_, v)| v)
    }
}

/// Whether an operation reads or writes, for read and write latency.
fn access(kind: &str, op: &str) -> &'static str {
    match kind {
        "kv" if matches!(op, "get" | "getWithMetadata" | "list") => "read",
        "kv" => "write",
        "r2" if matches!(op, "GetObject" | "HeadObject" | "ListObjects") => "read",
        "r2" => "write",
        _ => match op {
            "get" | "list" | "getAlarm" | "getDatabaseSize" => "read",
            "put" | "delete" | "deleteAll" | "setAlarm" | "deleteAlarm" | "transaction" => "write",
            "exec" => "sql",
            _ => "other",
        },
    }
}

fn deployed(m: &mut Exposition, workers: &[WorkerManifest], inv: Option<&Value>) {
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
        w.queues.iter().for_each(|b| put("queue", b.queue.clone()));
        for c in &w.queue_consumers {
            put("queue", c.queue.clone());
            if let Some(dlq) = &c.dead_letter_queue {
                put("queue", dlq.clone());
            }
        }
        w.crons
            .iter()
            .for_each(|c| put("cron", format!("{} {c}", w.name)));
        for b in &w.durable_objects {
            put(
                "do_class",
                format!("{}.{}", b.worker.as_deref().unwrap_or(&w.name), b.class),
            );
        }
        w.workflows
            .iter()
            .for_each(|b| put("workflow", b.name.clone()));
        w.ratelimits
            .iter()
            .for_each(|b| put("ratelimit", b.namespace.clone()));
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

fn storage(m: &mut Exposition, inv: &Value) {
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

fn node_health(m: &mut Exposition, n: &NodeReport, node: &Labels) {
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
        "1 if the node asks for traffic (its /healthz answers 200).",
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
    m.add(
        "celeiro_machine_cpus",
        "gauge",
        "CPUs of the node's machine.",
        node,
        p.machine_cpus as f64,
    );
    let mc = "celeiro_machine_cpu_seconds_total";
    m.add(
        mc,
        "counter",
        "The machine's CPU time, all cores.",
        &with(node, &[("mode", "busy")]),
        p.machine_cpu_busy_s,
    );
    m.add(
        mc,
        "counter",
        "The machine's CPU time, all cores.",
        &with(node, &[("mode", "idle")]),
        p.machine_cpu_idle_s,
    );
    let mem = "celeiro_machine_memory_bytes";
    m.add(
        mem,
        "gauge",
        "The machine's memory.",
        &with(node, &[("kind", "total")]),
        p.machine_memory_total_bytes as f64,
    );
    m.add(
        mem,
        "gauge",
        "The machine's memory.",
        &with(node, &[("kind", "available")]),
        p.machine_memory_available_bytes as f64,
    );
    m.add(
        "celeiro_machine_load1",
        "gauge",
        "The machine's one-minute load average.",
        node,
        p.machine_load1,
    );
}

/// The router's counts for all workers together.
fn router_stats(m: &mut Exposition, n: &NodeReport, node: &Labels) {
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
        if buckets.len() < s.latency_buckets.len() {
            buckets.resize(s.latency_buckets.len(), 0);
        }
        for (i, c) in s.latency_buckets.iter().enumerate() {
            buckets[i] += c;
        }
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

/// One trace family: a counter, an error counter, a duration histogram.
fn family(m: &mut Exposition, base: &str, what: &str, l: &Labels, s: &Series) {
    if s.n == 0 && s.b.is_empty() {
        return;
    }
    m.add(
        &format!("{base}_total"),
        "counter",
        &format!("{what}."),
        l,
        s.n as f64,
    );
    m.add(
        &format!("{base}_errors_total"),
        "counter",
        &format!("{what} that failed."),
        l,
        s.err as f64,
    );
    m.histogram(
        &format!("{base}_duration_seconds"),
        &format!("Duration of {}.", what.to_lowercase()),
        l,
        &s.b,
        s.ms,
        s.n,
    );
}

fn traces(m: &mut Exposition, n: &NodeReport, node: &Labels, user: &HashSet<&str>) {
    let t = &n.telemetry;
    m.add(
        "celeiro_telemetry_enabled",
        "gauge",
        "1 if the node counts workerd's traces.",
        node,
        f(t.enabled),
    );
    m.add(
        "celeiro_telemetry_spans_total",
        "counter",
        "Spans workerd exported to the node.",
        node,
        t.spans as f64,
    );
    m.add(
        "celeiro_telemetry_dropped_series_total",
        "counter",
        "Spans not counted because the node keeps too many series.",
        node,
        t.dropped_series as f64,
    );
    // Deployed workers, or celeiro's own services behind them (D1, KV, queues, Workflows...).
    let system = |l: &BTreeMap<String, String>| -> String {
        let svc = l.get("service").map(String::as_str).unwrap_or("");
        (!user.contains(svc)).to_string()
    };
    let get = |l: &BTreeMap<String, String>, k: &str| l.get(k).cloned().unwrap_or_default();

    let mut sum = Totals::default();
    for o in &t.series {
        let l = &o.l;
        match o.f.as_str() {
            "invocation" => sum.add(
                "invocation",
                vec![("handler", get(l, "handler")), ("system", system(l))],
                &o.s,
            ),
            "cron" if user.contains(get(l, "service").as_str()) => sum.add("cron", vec![], &o.s),
            "queue_batch" => sum.add("queue_batch", vec![], &o.s),
            "queue_send" => sum.add("queue_send", vec![], &o.s),
            "kv" => {
                let op = get(l, "op");
                let acc = access("kv", &op).to_string();
                sum.add(
                    "kv",
                    vec![("op", op), ("access", acc), ("cache", get(l, "cache"))],
                    &o.s,
                )
            }
            "r2" => {
                let op = get(l, "op");
                let acc = access("r2", &op).to_string();
                sum.add("r2", vec![("op", op), ("access", acc)], &o.s)
            }
            "d1" => sum.add("d1", vec![("op", get(l, "op"))], &o.s),
            "d1_db" => match l.get("method") {
                Some(method) => sum.add("d1_query", vec![("method", method.clone())], &o.s),
                None => sum.add("d1_rows", vec![], &o.s),
            },
            "do_storage" => {
                let op = get(l, "op");
                let acc = access("do", &op).to_string();
                sum.add(
                    "do",
                    vec![("op", op), ("access", acc), ("system", system(l))],
                    &o.s,
                )
            }
            "subrequest" => sum.add("subrequest", vec![], &o.s),
            _ => {}
        }
    }
    let out = |m: &mut Exposition, key: &'static str, base: &str, what: &str| {
        for (l, s) in sum.of(key) {
            let mut all = node.clone();
            all.extend(l.iter().cloned());
            family(m, base, what, &all, s);
        }
    };
    out(
        m,
        "invocation",
        "celeiro_invocations",
        "Invocations by handler (fetch, jsrpc, queue, scheduled, alarm); system: celeiro's own services",
    );
    out(m, "cron", "celeiro_cron_runs", "Cron trigger runs");
    out(
        m,
        "queue_batch",
        "celeiro_queue_batches",
        "Queue batches delivered to consumers",
    );
    out(
        m,
        "queue_send",
        "celeiro_queue_sends",
        "Queue sends by producers",
    );
    out(m, "kv", "celeiro_kv_operations", "KV operations");
    out(m, "r2", "celeiro_r2_operations", "R2 operations");
    out(
        m,
        "d1",
        "celeiro_d1_calls",
        "D1 calls from workers (all, run, first, raw, batch, exec)",
    );
    out(
        m,
        "d1_query",
        "celeiro_d1_queries",
        "Requests D1 databases served, by method",
    );
    out(
        m,
        "do",
        "celeiro_do_storage_operations",
        "Durable Object storage operations; access: read, write, sql",
    );
    out(
        m,
        "subrequest",
        "celeiro_subrequests",
        "Outgoing fetch() subrequests",
    );

    let x = |key: &'static str, k: &str| -> f64 {
        sum.of(key)
            .map(|(_, s)| s.x.get(k).copied().unwrap_or(0.0))
            .sum()
    };
    if sum.of("queue_batch").next().is_some() {
        m.add(
            "celeiro_queue_messages_delivered_total",
            "counter",
            "Messages delivered to consumers, in batches.",
            node,
            x("queue_batch", "messages"),
        );
    }
    let (bytes, help) = (
        "celeiro_r2_bytes_total",
        "Object bytes uploaded (in) and downloaded (out).",
    );
    m.add(
        bytes,
        "counter",
        help,
        &with(node, &[("direction", "in")]),
        x("r2", "bytes_in"),
    );
    m.add(
        bytes,
        "counter",
        help,
        &with(node, &[("direction", "out")]),
        x("r2", "bytes_out"),
    );
    m.add(
        "celeiro_d1_rows_read_total",
        "counter",
        "Rows D1 databases read (their SQLite's own count).",
        node,
        x("d1_rows", "rows_read"),
    );
    m.add(
        "celeiro_d1_rows_written_total",
        "counter",
        "Rows D1 databases wrote (their SQLite's own count).",
        node,
        x("d1_rows", "rows_written"),
    );

    let mut size = 0.0;
    let mut active: BTreeMap<String, f64> =
        [("false".to_string(), 0.0), ("true".to_string(), 0.0)].into();
    for g in &t.gauges {
        match g.f.as_str() {
            "d1_db_size" => size += g.v,
            "do_active" => *active.entry(system(&g.l)).or_default() += g.v,
            _ => {}
        }
    }
    m.add(
        "celeiro_d1_size_bytes",
        "gauge",
        "Size of the D1 databases the node leads (their SQLite files).",
        node,
        size,
    );
    for (sys, v) in active {
        m.add(
            "celeiro_do_active_objects",
            "gauge",
            "Durable Objects invoked on the node in the last five minutes.",
            &with(node, &[("system", &sys)]),
            v,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_stay_together() {
        let mut m = Exposition::default();
        let a = vec![("node", "a".to_string())];
        let b = vec![("node", "b".to_string())];
        m.add("x_total", "counter", "X.", &a, 1.0);
        m.add("y", "gauge", "Y.", &a, 2.5);
        m.add("x_total", "counter", "X.", &b, f64::NAN);
        m.histogram("d", "D.", &a, &[1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3], 1500.0, 3);
        let out = m.to_string();
        assert!(out.starts_with("# HELP x_total X.\n# TYPE x_total counter\nx_total{node=\"a\"} 1\nx_total{node=\"b\"} 0\n# HELP y"));
        assert!(out.contains("d_bucket{node=\"a\",le=\"0.005\"} 1\n"));
        assert!(out.contains(
            "d_bucket{node=\"a\",le=\"+Inf\"} 3\nd_sum{node=\"a\"} 1.5\nd_count{node=\"a\"} 3\n"
        ));
    }

    #[test]
    fn labels_are_escaped() {
        assert_eq!(
            labels(&[("v", "a\"b\\c\nd".to_string())]),
            r#"{v="a\"b\\c\nd"}"#
        );
        assert_eq!(labels(&[]), "{}");
    }

    #[test]
    fn access_classes() {
        assert_eq!(access("kv", "getWithMetadata"), "read");
        assert_eq!(access("r2", "PutObject"), "write");
        assert_eq!(access("do", "exec"), "sql");
        assert_eq!(access("do", "sync"), "other");
    }
}
