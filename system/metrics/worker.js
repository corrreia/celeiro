// celeiro metrics: a plain Worker that turns every node's heartbeat (via
// env.SYS) into Prometheus text. Scrape any node — the answer is the same,
// since it is built from S3, not from the node that serves it.
//
//   celeiro deploy system/metrics/worker.js --name metrics \
//     --host metrics.celeiro.example.com --sys read

const BUCKETS_MS = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 10000];
const CODE_CLASSES = ["1xx", "2xx", "3xx", "4xx", "5xx"];
/** Nodes silent for longer than this disappear from the output entirely. */
const FORGET_AFTER_MS = 60 * 60 * 1000;

const esc = (v) => String(v).replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\n/g, "\\n");
const labels = (l) => "{" + Object.entries(l).map(([k, v]) => `${k}="${esc(v)}"`).join(",") + "}";

class Exposition {
  #families = new Map();
  add(name, type, help, lbls, value) {
    let f = this.#families.get(name);
    if (!f) this.#families.set(name, (f = { type, help, lines: [] }));
    f.lines.push(`${name}${labels(lbls)} ${Number.isFinite(value) ? value : 0}`);
  }
  /** Histogram lines share one family under the base name. */
  addRaw(family, type, help, line) {
    let f = this.#families.get(family);
    if (!f) this.#families.set(family, (f = { type, help, lines: [] }));
    f.lines.push(line);
  }
  toString() {
    let out = "";
    for (const [name, f] of this.#families) out += `# HELP ${name} ${f.help}\n# TYPE ${name} ${f.type}\n${f.lines.join("\n")}\n`;
    return out;
  }
}

async function render(env) {
  const [nodes, workers] = await Promise.all([env.SYS.nodes.list(), env.SYS.workers.list()]);
  const m = new Exposition();
  const now = Date.now();

  for (const w of workers) {
    m.add("celeiro_worker_info", "gauge", "Deployed workers and their live version.", { worker: w.name, version: w.version }, 1);
  }

  for (const n of nodes) {
    if (n.age_ms > FORGET_AFTER_MS) continue;
    const node = { node: n.node };
    m.add("celeiro_node_up", "gauge", "1 if the node's heartbeat is fresh.", node, n.stale ? 0 : 1);
    m.add("celeiro_node_heartbeat_age_seconds", "gauge", "Seconds since the node's last heartbeat.", node, n.age_ms / 1000);
    // A stale node's counters would be frozen, not real: leave them out so
    // they go stale in Prometheus too.
    if (n.stale) continue;
    m.add("celeiro_node_info", "gauge", "Node build information.", { ...node, version: n.celeiro_version }, 1);
    m.add("celeiro_node_start_time_seconds", "gauge", "When the node process started.", node, n.started_ms / 1000);
    m.add("celeiro_node_generation", "gauge", "Current workerd generation on the node.", node, n.generation);
    m.add("celeiro_node_workers_loaded", "gauge", "Workers loaded in the node's workerd.", node, n.workers_loaded);
    m.add("celeiro_workerd_restarts_total", "counter", "workerd crashes the node recovered from.", node, n.workerd_restarts);
    m.add("celeiro_generation_failures_total", "counter", "Generations that failed to start.", node, n.generation_failures);
    m.add("celeiro_unrouted_requests_total", "counter", "Requests for a host no worker claims.", node, n.unrouted_requests);

    for (const [worker, s] of Object.entries(n.workers ?? {})) {
      const l = { ...node, worker };
      s.status.forEach((count, i) => {
        m.add("celeiro_requests_total", "counter", "Requests by worker and response class.", { ...l, code: CODE_CLASSES[i] }, count);
      });
      m.add("celeiro_upstream_errors_total", "counter", "Requests the router could not deliver to workerd.", l, s.upstream_errors);
      const h = "celeiro_request_duration_seconds";
      const help = "Time to response headers, router to workerd and back.";
      s.latency_buckets.forEach((count, i) => {
        const le = i < BUCKETS_MS.length ? String(BUCKETS_MS[i] / 1000) : "+Inf";
        m.addRaw(h, "histogram", help, `${h}_bucket${labels({ ...l, le })} ${count}`);
      });
      m.addRaw(h, "histogram", help, `${h}_sum${labels(l)} ${s.latency_sum_ms / 1000}`);
      m.addRaw(h, "histogram", help, `${h}_count${labels(l)} ${s.requests}`);
    }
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
    return new Response("celeiro metrics — scrape /metrics\n", { headers: { "content-type": "text/plain" } });
  },
};
