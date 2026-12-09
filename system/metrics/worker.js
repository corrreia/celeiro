// celeiro metrics: a plain Worker that turns every node's heartbeat and the
// bucket inventory (via env.SYS) into Prometheus text. Scrape any node: the
// answer is the same, since it is built from S3, not from the node that
// serves it. Every per-node series carries `node`; sum it away for the
// cluster.
//
//   celeiro deploy system/metrics/worker.js --name metrics \
//     --host metrics.celeiro.example.com --sys read
//
// Families:
//   cluster    celeiro_resources, celeiro_*_info (what is deployed)
//   nodes      celeiro_node_*, celeiro_process_*, celeiro_machine_*
//   requests   celeiro_requests_total, celeiro_request_duration_seconds (the router)
//   workerd    celeiro_invocations_total, celeiro_kv_operations_total,
//              celeiro_r2_operations_total, celeiro_d1_*, celeiro_queue_*,
//              celeiro_cron_*, celeiro_do_*, celeiro_subrequests_total
//              (workerd's traces, counted by each node)
//   storage    celeiro_storage_*, celeiro_*_storage_bytes (the bucket)

const BUCKETS_MS = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 10000];
const CODE_CLASSES = ["1xx", "2xx", "3xx", "4xx", "5xx"];
/** Nodes silent for longer than this disappear from the output entirely. */
const FORGET_AFTER_MS = 60 * 60 * 1000;

const esc = (v) => String(v).replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\n/g, "\\n");
const labels = (l) => "{" + Object.entries(l).map(([k, v]) => `${k}="${esc(v)}"`).join(",") + "}";

class Exposition {
  #families = new Map();
  add(name, type, help, lbls, value) {
    this.addRaw(name, type, help, `${name}${labels(lbls)} ${Number.isFinite(value) ? value : 0}`);
  }
  /** Lines of one family stay together, whatever order they come in. */
  addRaw(family, type, help, line) {
    let f = this.#families.get(family);
    if (!f) this.#families.set(family, (f = { type, help, lines: [] }));
    f.lines.push(line);
  }
  /** A histogram from cumulative bucket counts (the last is +Inf) and a sum in ms. */
  histogram(name, help, lbls, buckets, sumMs, count) {
    if (!buckets?.length) return;
    buckets.forEach((c, i) => {
      const le = i < BUCKETS_MS.length ? String(BUCKETS_MS[i] / 1000) : "+Inf";
      this.addRaw(name, "histogram", help, `${name}_bucket${labels({ ...lbls, le })} ${c}`);
    });
    this.addRaw(name, "histogram", help, `${name}_sum${labels(lbls)} ${sumMs / 1000}`);
    this.addRaw(name, "histogram", help, `${name}_count${labels(lbls)} ${count}`);
  }
  toString() {
    let out = "";
    for (const [name, f] of this.#families) out += `# HELP ${name} ${f.help}\n# TYPE ${name} ${f.type}\n${f.lines.join("\n")}\n`;
    return out;
  }
}

/** Bindings of every worker, to name what traces only know by binding. */
function catalog(workers) {
  const names = new Set(workers.map((w) => w.name));
  const by = (list, key) => Object.fromEntries((list ?? []).map((b) => [b.binding, b[key]]));
  const sole = (list, key) => (list?.length === 1 ? list[0][key] : "");
  const w = {};
  for (const m of workers) {
    w[m.name] = {
      kv: by(m.kv_namespaces, "namespace"),
      r2: by(m.r2_buckets, "bucket"),
      // D1 and queue-send spans don't name the binding; a single one is unambiguous.
      d1: sole(m.d1_databases, "database"),
      queue: sole(m.queues, "queue"),
    };
  }
  return { names, w };
}

function deployed(m, workers) {
  const count = {};
  const kinds = { worker: new Set(), d1: new Set(), kv: new Set(), r2: new Set(), queue: new Set(), cron: new Set(), do_class: new Set(), workflow: new Set(), ratelimit: new Set() };
  for (const w of workers) {
    kinds.worker.add(w.name);
    m.add("celeiro_worker_info", "gauge", "Deployed workers and their live version.", { worker: w.name, version: w.version }, 1);
    for (const b of w.d1_databases ?? []) {
      kinds.d1.add(b.database);
      m.add("celeiro_d1_database_info", "gauge", "D1 databases and the workers bound to them.", { database: b.database, worker: w.name, binding: b.binding }, 1);
    }
    for (const b of w.kv_namespaces ?? []) {
      kinds.kv.add(b.namespace);
      m.add("celeiro_kv_namespace_info", "gauge", "KV namespaces and the workers bound to them.", { namespace: b.namespace, worker: w.name, binding: b.binding }, 1);
    }
    for (const b of w.r2_buckets ?? []) {
      kinds.r2.add(b.bucket);
      m.add("celeiro_r2_bucket_info", "gauge", "R2 buckets and the workers bound to them.", { bucket: b.bucket, worker: w.name, binding: b.binding }, 1);
    }
    const queue = (q, role) => {
      kinds.queue.add(q);
      m.add("celeiro_queue_info", "gauge", "Queues and the workers producing to or consuming them.", { queue: q, worker: w.name, role }, 1);
    };
    for (const b of w.queues ?? []) queue(b.queue, "producer");
    for (const c of w.queue_consumers ?? []) {
      queue(c.queue, "consumer");
      if (c.dead_letter_queue) queue(c.dead_letter_queue, "dead_letter");
    }
    for (const c of w.crons ?? []) {
      kinds.cron.add(`${w.name} ${c}`);
      m.add("celeiro_cron_info", "gauge", "Cron triggers.", { worker: w.name, cron: c }, 1);
    }
    for (const b of w.durable_objects ?? []) {
      const owner = b.worker ?? w.name;
      if (kinds.do_class.has(`${owner}.${b.class}`)) continue;
      kinds.do_class.add(`${owner}.${b.class}`);
      m.add("celeiro_do_class_info", "gauge", "Durable Object classes.", { worker: owner, class: b.class }, 1);
    }
    for (const f of w.workflows ?? []) {
      kinds.workflow.add(f.name);
      m.add("celeiro_workflow_info", "gauge", "Workflows and the worker running them.", { workflow: f.name, worker: w.name, class: f.class, binding: f.binding }, 1);
    }
    for (const r of w.ratelimits ?? []) {
      kinds.ratelimit.add(r.namespace);
      m.add("celeiro_ratelimit_info", "gauge", "Rate limits: calls allowed per key and period, counted on each node.", { namespace: r.namespace, worker: w.name, binding: r.binding, period: String(r.period) }, r.limit);
    }
  }
  for (const [kind, set] of Object.entries(kinds)) count[kind] = set.size;
  for (const [kind, n] of Object.entries(count)) {
    m.add("celeiro_resources", "gauge", "Deployed workers, D1 databases, KV namespaces, R2 buckets, queues, cron triggers, Durable Object classes, Workflows and rate limit namespaces.", { kind }, n);
  }
}

function nodeHealth(m, n) {
  const node = { node: n.node };
  m.add("celeiro_node_info", "gauge", "Node build information.", { ...node, version: n.celeiro_version }, 1);
  m.add("celeiro_node_start_time_seconds", "gauge", "When the node process started.", node, n.started_ms / 1000);
  m.add("celeiro_node_generation", "gauge", "Current workerd generation on the node.", node, n.generation);
  m.add("celeiro_node_workers_loaded", "gauge", "Workers loaded in the node's workerd.", node, n.workers_loaded);
  m.add("celeiro_workerd_restarts_total", "counter", "workerd crashes the node recovered from.", node, n.workerd_restarts);
  m.add("celeiro_generation_failures_total", "counter", "Generations that failed to start.", node, n.generation_failures);
  m.add("celeiro_unrouted_requests_total", "counter", "Requests for a host no worker claims.", node, n.unrouted_requests);

  const p = n.process;
  if (p) {
    const cpu = "celeiro_process_cpu_seconds_total", rss = "celeiro_process_resident_memory_bytes";
    m.add(cpu, "counter", "CPU seconds used by celeiro and by its workerd processes.", { ...node, process: "celeiro" }, p.celeiro_cpu_s);
    m.add(cpu, "counter", "CPU seconds used by celeiro and by its workerd processes.", { ...node, process: "workerd" }, p.workerd_cpu_s);
    m.add(rss, "gauge", "Resident memory of celeiro and of its workerd processes.", { ...node, process: "celeiro" }, p.celeiro_rss_bytes);
    m.add(rss, "gauge", "Resident memory of celeiro and of its workerd processes.", { ...node, process: "workerd" }, p.workerd_rss_bytes);
    m.add("celeiro_workerd_processes", "gauge", "Running workerd processes (two while a generation swaps).", node, p.workerd_processes);
    m.add("celeiro_machine_cpus", "gauge", "CPUs of the node's machine.", node, p.machine_cpus);
    const mc = "celeiro_machine_cpu_seconds_total";
    m.add(mc, "counter", "The machine's CPU time, all cores.", { ...node, mode: "busy" }, p.machine_cpu_busy_s);
    m.add(mc, "counter", "The machine's CPU time, all cores.", { ...node, mode: "idle" }, p.machine_cpu_idle_s);
    const mem = "celeiro_machine_memory_bytes";
    m.add(mem, "gauge", "The machine's memory.", { ...node, kind: "total" }, p.machine_memory_total_bytes);
    m.add(mem, "gauge", "The machine's memory.", { ...node, kind: "available" }, p.machine_memory_available_bytes);
    m.add("celeiro_machine_load1", "gauge", "The machine's one-minute load average.", node, p.machine_load1);
  }
}

function routerStats(m, n) {
  for (const [worker, s] of Object.entries(n.workers ?? {})) {
    const l = { node: n.node, worker };
    s.status.forEach((count, i) => {
      m.add("celeiro_requests_total", "counter", "Requests by worker and response class.", { ...l, code: CODE_CLASSES[i] }, count);
    });
    m.add("celeiro_upstream_errors_total", "counter", "Requests the router could not deliver to workerd.", l, s.upstream_errors);
    m.histogram("celeiro_request_duration_seconds", "Time to response headers, router to workerd and back.", l, s.latency_buckets, s.latency_sum_ms, s.requests);
  }
}

/** One trace family: a counter, an error counter, a duration histogram. */
function family(m, base, what, lbls, s) {
  if (!s.n && !s.b?.length) return;
  m.add(`${base}_total`, "counter", `${what}.`, lbls, s.n);
  m.add(`${base}_errors_total`, "counter", `${what} that failed.`, lbls, s.err);
  m.histogram(`${base}_duration_seconds`, `Duration of ${what.toLowerCase()}.`, lbls, s.b, s.ms, s.n);
}

function traces(m, n, cat, d1ById) {
  const t = n.telemetry;
  if (!t) return;
  const node = { node: n.node };
  m.add("celeiro_telemetry_enabled", "gauge", "1 if the node counts workerd's traces.", node, t.enabled ? 1 : 0);
  m.add("celeiro_telemetry_spans_total", "counter", "Spans workerd exported to the node.", node, t.spans);
  m.add("celeiro_telemetry_dropped_series_total", "counter", "Spans not counted because the node keeps too many series.", node, t.dropped_series);
  const who = (service) => ({ worker: service, system: cat.names.has(service) ? "false" : "true" });

  for (const { f, l, ...s } of t.series) {
    const w = cat.w[l.service] ?? {};
    switch (f) {
      case "invocation":
        family(m, "celeiro_invocations", "Invocations by handler (fetch, jsrpc, queue, scheduled, alarm) and Durable Object class",
          { ...node, ...who(l.service), handler: l.handler, class: l.class }, s);
        break;
      case "cron":
        if (cat.names.has(l.service)) family(m, "celeiro_cron_runs", "Cron trigger runs", { ...node, worker: l.service, cron: l.cron }, s);
        break;
      case "queue_batch": {
        const lb = { ...node, worker: l.service, queue: l.queue };
        family(m, "celeiro_queue_batches", "Queue batches delivered to consumers", lb, s);
        m.add("celeiro_queue_messages_delivered_total", "counter", "Messages delivered to consumers, in batches.", lb, s.x?.messages ?? 0);
        break;
      }
      case "queue_send":
        family(m, "celeiro_queue_sends", "Queue sends by producers", { ...node, worker: l.service, queue: w.queue ?? "", op: l.op }, s);
        break;
      case "kv":
        family(m, "celeiro_kv_operations", "KV operations", { ...node, worker: l.service, binding: l.binding, namespace: w.kv?.[l.binding] ?? "", op: l.op, cache: l.cache }, s);
        break;
      case "r2": {
        const lb = { ...node, worker: l.service, binding: l.binding, bucket: w.r2?.[l.binding] ?? "", op: l.op };
        family(m, "celeiro_r2_operations", "R2 operations", lb, s);
        // Only operations that move object bodies: uploads in, reads out.
        const bytes = "celeiro_r2_bytes_total", help = "Object bytes uploaded (in) and downloaded (out).";
        if (/Put|Upload/.test(l.op) || s.x?.bytes_in) m.add(bytes, "counter", help, { ...lb, direction: "in" }, s.x?.bytes_in ?? 0);
        if (l.op === "GetObject" || s.x?.bytes_out) m.add(bytes, "counter", help, { ...lb, direction: "out" }, s.x?.bytes_out ?? 0);
        break;
      }
      case "d1": {
        const lb = { ...node, worker: l.service, database: w.d1 ?? "", op: l.op };
        family(m, "celeiro_d1_calls", "D1 calls from workers (all, run, first, raw, batch, exec)", lb, s);
        m.add("celeiro_d1_call_rows_read_total", "counter", "Rows read by workers' D1 calls.", lb, s.x?.rows_read ?? 0);
        m.add("celeiro_d1_call_rows_written_total", "counter", "Rows written by workers' D1 calls.", lb, s.x?.rows_written ?? 0);
        break;
      }
      case "d1_db": {
        const lb = { ...node, database: d1ById[l.object] ?? `unknown:${l.object.slice(0, 12)}` };
        if (l.method) family(m, "celeiro_d1_queries", "Requests a D1 database served, by method", { ...lb, method: l.method }, s);
        else {
          m.add("celeiro_d1_rows_read_total", "counter", "Rows a D1 database read (its SQLite's own count).", lb, s.x?.rows_read ?? 0);
          m.add("celeiro_d1_rows_written_total", "counter", "Rows a D1 database wrote (its SQLite's own count).", lb, s.x?.rows_written ?? 0);
        }
        break;
      }
      case "do_storage":
        family(m, "celeiro_do_storage_operations", "Durable Object storage operations", { ...node, ...who(l.service), class: l.class, op: l.op }, s);
        break;
      case "subrequest":
        family(m, "celeiro_subrequests", "Outgoing fetch() subrequests", { ...node, ...who(l.service) }, s);
        break;
    }
  }
  for (const { f, l, v } of t.gauges) {
    if (f === "d1_db_size") {
      m.add("celeiro_d1_database_size_bytes", "gauge", "Size of a D1 database's SQLite file, last seen by the node leading it.",
        { ...node, database: d1ById[l.object] ?? `unknown:${l.object.slice(0, 12)}` }, v);
    } else if (f === "do_active") {
      m.add("celeiro_do_active_objects", "gauge", "Durable Objects invoked on the node in the last five minutes.", { ...node, ...who(l.service), class: l.class }, v);
    }
  }
}

function storage(m, inv) {
  for (const [area, u] of Object.entries(inv.areas)) {
    m.add("celeiro_storage_bytes", "gauge", "Bucket bytes by area: workers, durable_objects, r2, kv_blobs, cluster, celeiro, other.", { area }, u.bytes);
    m.add("celeiro_storage_objects", "gauge", "Bucket objects by area.", { area }, u.objects);
  }
  m.add("celeiro_storage_orphaned_bytes", "gauge", "Durable Object storage no deployed binding explains (deleted workers, old classes).", {}, inv.orphaned.bytes);
  m.add("celeiro_storage_orphaned_objects", "gauge", "Bucket objects of orphaned Durable Object storage.", {}, inv.orphaned.objects);
  for (const d of inv.d1) m.add("celeiro_d1_database_storage_bytes", "gauge", "Bucket bytes of a D1 database (snapshots and log).", { database: d.name }, d.bytes);
  for (const k of inv.kv) m.add("celeiro_kv_namespace_storage_bytes", "gauge", "Bucket bytes of a KV namespace (snapshots and log; large values live in kv_blobs).", { namespace: k.name }, k.bytes);
  for (const q of inv.queues) {
    m.add("celeiro_queue_storage_bytes", "gauge", "Bucket bytes of a queue's shards: grows with its backlog.", { queue: q.name }, q.bytes);
    m.add("celeiro_queue_shards", "gauge", "Shards of a queue that hold state.", { queue: q.name }, q.durable_objects);
  }
  for (const b of inv.r2) {
    m.add("celeiro_r2_bucket_bytes", "gauge", "Bytes stored in an R2 bucket.", { bucket: b.name }, b.bytes);
    m.add("celeiro_r2_bucket_objects", "gauge", "Objects in an R2 bucket.", { bucket: b.name }, b.objects);
  }
  for (const c of inv.classes) {
    m.add("celeiro_do_objects", "gauge", "Durable Objects of a class with storage in the bucket.", { worker: c.worker, class: c.name }, c.durable_objects);
    m.add("celeiro_do_storage_bytes", "gauge", "Bucket bytes of a Durable Object class.", { worker: c.worker, class: c.name }, c.bytes);
  }
  for (const f of inv.workflows ?? []) {
    m.add("celeiro_workflow_instances", "gauge", "Workflow instances with storage in the bucket (finished ones stay until their retention ends).", { workflow: f.name, worker: f.worker }, f.durable_objects);
    m.add("celeiro_workflow_storage_bytes", "gauge", "Bucket bytes of a Workflow's instances.", { workflow: f.name, worker: f.worker }, f.bytes);
  }
  m.add("celeiro_inventory_scan_seconds", "gauge", "How long the last bucket listing took.", {}, inv.took_ms / 1000);
  m.add("celeiro_inventory_age_seconds", "gauge", "Age of the bucket listing these storage figures come from.", {}, (Date.now() - inv.scanned_ms) / 1000);
}

async function render(env) {
  const [nodes, workers, inv] = await Promise.all([
    env.SYS.nodes.list(),
    env.SYS.workers.list(),
    env.SYS.inventory().catch((e) => ({ error: e.message })),
  ]);
  const m = new Exposition();
  const now = Date.now();
  const cat = catalog(workers);

  deployed(m, workers);

  const d1ById = {};
  if (!inv.error) for (const d of inv.d1) for (const id of d.ids ?? []) d1ById[id] = d.name;
  m.add("celeiro_inventory_up", "gauge", "1 if the bucket inventory could be read.", {}, inv.error ? 0 : 1);
  if (!inv.error) storage(m, inv);

  for (const n of nodes) {
    if (n.age_ms > FORGET_AFTER_MS) continue;
    const node = { node: n.node };
    m.add("celeiro_node_up", "gauge", "1 if the node's heartbeat is fresh.", node, n.stale ? 0 : 1);
    m.add("celeiro_node_heartbeat_age_seconds", "gauge", "Seconds since the node's last heartbeat.", node, n.age_ms / 1000);
    // A stale node's counters would be frozen, not real: leave them out so
    // they go stale in Prometheus too.
    if (n.stale) continue;
    nodeHealth(m, n);
    routerStats(m, n);
    traces(m, n, cat, d1ById);
  }
  m.add("celeiro_metrics_render_seconds", "gauge", "Time this worker took to build the exposition.", {}, (Date.now() - now) / 1000);
  return m.toString();
}

export default {
  async fetch(req, env) {
    const url = new URL(req.url);
    if (url.pathname === "/metrics") {
      try {
        return new Response(await render(env), { headers: { "content-type": "text/plain; version=0.0.4; charset=utf-8" } });
      } catch (e) {
        return new Response(`# celeiro metrics failed: ${e.message}\n`, { status: 500 });
      }
    }
    return new Response("celeiro metrics: scrape /metrics\n", { headers: { "content-type": "text/plain" } });
  },
};
