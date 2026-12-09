// celeiro metrics: a plain Worker that turns every node's heartbeat and the
// bucket inventory (via env.SYS) into Prometheus text, for the platform as a
// whole: how busy, how fast and how big celeiro is. Scrape any node: the
// answer is the same, since it is built from S3, not from the node that
// serves it. Every per-node series carries `node`; sum it away for the
// cluster.
//
//   celeiro deploy system/metrics/worker.js --name metrics \
//     --host metrics.celeiro.example.com --sys read
//
// Labels are `node` and small fixed sets (op, handler, code, access, ...),
// never a worker, database, bucket or class: series stay few however much is
// deployed. The heartbeats this reads (env.SYS.nodes.list()) keep the detail
// per worker and binding, for a metrics Worker of your own.
//
// Families:
//   cluster    celeiro_resources, celeiro_resource_storage_bytes (what is deployed)
//   nodes      celeiro_node_*, celeiro_process_*, celeiro_machine_*
//   requests   celeiro_requests_total, celeiro_request_duration_seconds (the router)
//   workerd    celeiro_invocations_*, celeiro_kv_operations_*, celeiro_r2_*,
//              celeiro_d1_*, celeiro_queue_*, celeiro_cron_runs_*, celeiro_do_*,
//              celeiro_subrequests_* (workerd's traces, counted by each node)
//   storage    celeiro_storage_* (the bucket)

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

/** Sums series that share labels once the detailed ones are dropped. */
class Totals {
  #series = new Map();
  /** A trace series: count, errors, duration sum and buckets, extras. */
  add(key, lbls, s) {
    const id = key + labels(lbls);
    let t = this.#series.get(id);
    if (!t) this.#series.set(id, (t = { key, lbls, n: 0, err: 0, ms: 0, b: [], x: {} }));
    t.n += s.n ?? 0;
    t.err += s.err ?? 0;
    t.ms += s.ms ?? 0;
    (s.b ?? []).forEach((c, i) => (t.b[i] = (t.b[i] ?? 0) + c));
    for (const [k, v] of Object.entries(s.x ?? {})) t.x[k] = (t.x[k] ?? 0) + v;
  }
  *of(key) {
    for (const t of this.#series.values()) if (t.key === key) yield t;
  }
}

// Whether an operation reads or writes, for read and write latency.
const KV_READS = new Set(["get", "getWithMetadata", "list"]);
const R2_READS = new Set(["GetObject", "HeadObject", "ListObjects"]);
const DO_READS = new Set(["get", "list", "getAlarm", "getDatabaseSize"]);
const DO_WRITES = new Set(["put", "delete", "deleteAll", "setAlarm", "deleteAlarm", "transaction"]);
const access = {
  kv: (op) => (KV_READS.has(op) ? "read" : "write"),
  r2: (op) => (R2_READS.has(op) ? "read" : "write"),
  do: (op) => (DO_READS.has(op) ? "read" : DO_WRITES.has(op) ? "write" : op === "exec" ? "sql" : "other"),
};

function deployed(m, workers, inv) {
  const kinds = { worker: new Set(), d1: new Set(), kv: new Set(), r2: new Set(), queue: new Set(), cron: new Set(), do_class: new Set(), workflow: new Set(), ratelimit: new Set() };
  for (const w of workers) {
    kinds.worker.add(w.name);
    for (const b of w.d1_databases ?? []) kinds.d1.add(b.database);
    for (const b of w.kv_namespaces ?? []) kinds.kv.add(b.namespace);
    for (const b of w.r2_buckets ?? []) kinds.r2.add(b.bucket);
    for (const b of w.queues ?? []) kinds.queue.add(b.queue);
    for (const c of w.queue_consumers ?? []) {
      kinds.queue.add(c.queue);
      if (c.dead_letter_queue) kinds.queue.add(c.dead_letter_queue);
    }
    for (const c of w.crons ?? []) kinds.cron.add(`${w.name} ${c}`);
    for (const b of w.durable_objects ?? []) kinds.do_class.add(`${b.worker ?? w.name}.${b.class}`);
    for (const f of w.workflows ?? []) kinds.workflow.add(f.name);
    for (const r of w.ratelimits ?? []) kinds.ratelimit.add(r.namespace);
  }
  for (const [kind, set] of Object.entries(kinds)) {
    m.add("celeiro_resources", "gauge", "Deployed workers, D1 databases, KV namespaces, R2 buckets, queues, cron triggers, Durable Object classes, Workflows and rate limit namespaces.", { kind }, set.size);
  }
  if (inv.error) return;
  // What each kind holds in the bucket, summed over its databases, buckets, classes...
  const sum = (list, f) => (list ?? []).reduce((a, x) => a + (f(x) ?? 0), 0);
  const held = {
    d1: inv.d1, kv: inv.kv, queue: inv.queues, r2: inv.r2, do_class: inv.classes, workflow: inv.workflows,
  };
  for (const [kind, list] of Object.entries(held)) {
    m.add("celeiro_resource_storage_bytes", "gauge", "Bucket bytes held by each kind of resource (D1 and KV snapshots and logs, queue backlogs, R2 objects, Durable Object and Workflow state).", { kind }, sum(list, (x) => x.bytes));
  }
  m.add("celeiro_r2_objects", "gauge", "Objects in all R2 buckets.", {}, sum(inv.r2, (x) => x.objects));
  m.add("celeiro_do_objects", "gauge", "Durable Objects of user classes with storage in the bucket.", {}, sum(inv.classes, (x) => x.durable_objects));
  m.add("celeiro_workflow_instances", "gauge", "Workflow instances with storage in the bucket (finished ones stay until their retention ends).", {}, sum(inv.workflows, (x) => x.durable_objects));
  m.add("celeiro_queue_shards", "gauge", "Queue shards that hold state.", {}, sum(inv.queues, (x) => x.durable_objects));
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

/** The router's counts for all workers together. */
function routerStats(m, n) {
  const node = { node: n.node };
  const codes = CODE_CLASSES.map(() => 0);
  const all = { n: 0, ms: 0, b: [], upstream: 0 };
  for (const s of Object.values(n.workers ?? {})) {
    s.status.forEach((c, i) => (codes[i] += c));
    all.n += s.requests;
    all.ms += s.latency_sum_ms;
    all.upstream += s.upstream_errors;
    (s.latency_buckets ?? []).forEach((c, i) => (all.b[i] = (all.b[i] ?? 0) + c));
  }
  codes.forEach((c, i) => m.add("celeiro_requests_total", "counter", "Requests to all workers, by response class.", { ...node, code: CODE_CLASSES[i] }, c));
  m.add("celeiro_upstream_errors_total", "counter", "Requests the router could not deliver to workerd.", node, all.upstream);
  m.histogram("celeiro_request_duration_seconds", "Time to response headers, router to workerd and back, all workers.", node, all.b, all.ms, all.n);
}

/** One trace family: a counter, an error counter, a duration histogram. */
function family(m, base, what, lbls, s) {
  if (!s.n && !s.b?.length) return;
  m.add(`${base}_total`, "counter", `${what}.`, lbls, s.n);
  m.add(`${base}_errors_total`, "counter", `${what} that failed.`, lbls, s.err);
  m.histogram(`${base}_duration_seconds`, `Duration of ${what.toLowerCase()}.`, lbls, s.b, s.ms, s.n);
}

function traces(m, n, userWorkers) {
  const t = n.telemetry;
  if (!t) return;
  const node = { node: n.node };
  m.add("celeiro_telemetry_enabled", "gauge", "1 if the node counts workerd's traces.", node, t.enabled ? 1 : 0);
  m.add("celeiro_telemetry_spans_total", "counter", "Spans workerd exported to the node.", node, t.spans);
  m.add("celeiro_telemetry_dropped_series_total", "counter", "Spans not counted because the node keeps too many series.", node, t.dropped_series);
  // Deployed workers, or celeiro's own services behind them (D1, KV, queues, Workflows...).
  const system = (service) => (userWorkers.has(service) ? "false" : "true");

  const sum = new Totals();
  for (const { f, l, ...s } of t.series) {
    switch (f) {
      case "invocation":
        sum.add("invocation", { handler: l.handler, system: system(l.service) }, s);
        break;
      case "cron":
        if (userWorkers.has(l.service)) sum.add("cron", {}, s);
        break;
      case "queue_batch":
        sum.add("queue_batch", {}, s);
        break;
      case "queue_send":
        sum.add("queue_send", {}, s);
        break;
      case "kv":
        sum.add("kv", { op: l.op, access: access.kv(l.op), cache: l.cache }, s);
        break;
      case "r2":
        sum.add("r2", { op: l.op, access: access.r2(l.op) }, s);
        break;
      case "d1":
        sum.add("d1", { op: l.op }, s);
        break;
      case "d1_db":
        if (l.method) sum.add("d1_query", { method: l.method }, s);
        else sum.add("d1_rows", {}, s);
        break;
      case "do_storage":
        sum.add("do", { op: l.op, access: access.do(l.op), system: system(l.service) }, s);
        break;
      case "subrequest":
        sum.add("subrequest", {}, s);
        break;
    }
  }
  const out = (key, base, what) => {
    for (const x of sum.of(key)) family(m, base, what, { ...node, ...x.lbls }, x);
  };
  out("invocation", "celeiro_invocations", "Invocations by handler (fetch, jsrpc, queue, scheduled, alarm); system: celeiro's own services");
  out("cron", "celeiro_cron_runs", "Cron trigger runs");
  out("queue_batch", "celeiro_queue_batches", "Queue batches delivered to consumers");
  for (const x of sum.of("queue_batch")) m.add("celeiro_queue_messages_delivered_total", "counter", "Messages delivered to consumers, in batches.", node, x.x.messages ?? 0);
  out("queue_send", "celeiro_queue_sends", "Queue sends by producers");
  out("kv", "celeiro_kv_operations", "KV operations");
  out("r2", "celeiro_r2_operations", "R2 operations");
  const bytes = "celeiro_r2_bytes_total", help = "Object bytes uploaded (in) and downloaded (out).";
  let rin = 0, rout = 0;
  for (const x of sum.of("r2")) (rin += x.x.bytes_in ?? 0), (rout += x.x.bytes_out ?? 0);
  m.add(bytes, "counter", help, { ...node, direction: "in" }, rin);
  m.add(bytes, "counter", help, { ...node, direction: "out" }, rout);
  out("d1", "celeiro_d1_calls", "D1 calls from workers (all, run, first, raw, batch, exec)");
  out("d1_query", "celeiro_d1_queries", "Requests D1 databases served, by method");
  let read = 0, written = 0;
  for (const x of sum.of("d1_rows")) (read += x.x.rows_read ?? 0), (written += x.x.rows_written ?? 0);
  m.add("celeiro_d1_rows_read_total", "counter", "Rows D1 databases read (their SQLite's own count).", node, read);
  m.add("celeiro_d1_rows_written_total", "counter", "Rows D1 databases wrote (their SQLite's own count).", node, written);
  out("do", "celeiro_do_storage_operations", "Durable Object storage operations; access: read, write, sql");
  out("subrequest", "celeiro_subrequests", "Outgoing fetch() subrequests");

  let size = 0;
  const active = { true: 0, false: 0 };
  for (const { f, l, v } of t.gauges) {
    if (f === "d1_db_size") size += v;
    else if (f === "do_active") active[system(l.service)] += v;
  }
  m.add("celeiro_d1_size_bytes", "gauge", "Size of the D1 databases the node leads (their SQLite files).", node, size);
  for (const [sys, v] of Object.entries(active)) {
    m.add("celeiro_do_active_objects", "gauge", "Durable Objects invoked on the node in the last five minutes.", { ...node, system: sys }, v);
  }
}

function storage(m, inv) {
  for (const [area, u] of Object.entries(inv.areas)) {
    m.add("celeiro_storage_bytes", "gauge", "Bucket bytes by area: workers, durable_objects, r2, kv_blobs, cluster, celeiro, other.", { area }, u.bytes);
    m.add("celeiro_storage_objects", "gauge", "Bucket objects by area.", { area }, u.objects);
  }
  m.add("celeiro_storage_orphaned_bytes", "gauge", "Durable Object storage no deployed binding explains (deleted workers, old classes).", {}, inv.orphaned.bytes);
  m.add("celeiro_storage_orphaned_objects", "gauge", "Bucket objects of orphaned Durable Object storage.", {}, inv.orphaned.objects);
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
  const userWorkers = new Set(workers.map((w) => w.name));

  deployed(m, workers, inv);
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
    traces(m, n, userWorkers);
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
