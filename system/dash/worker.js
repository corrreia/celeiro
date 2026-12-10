// celeiro dashboard: a plain Worker with an admin SYS grant. The page polls
// /api/state and works out rates from the difference between polls, so the
// dashboard itself keeps no state.
//
//   celeiro deploy -c system/dash --host dash.celeiro.example.com --sys admin
//
// No login yet: anyone who can reach the host can roll back or delete
// workers. Keep it on a trusted network.

const json = (v, status = 200) => Response.json(v, { status, headers: { "cache-control": "no-store" } });

async function api(req, env, url) {
  const parts = url.pathname.split("/").filter(Boolean).slice(1); // drop "api"
  if (req.method === "GET" && parts[0] === "state") {
    const [nodes, workers] = await Promise.all([env.SYS.nodes.list(), env.SYS.workers.list()]);
    // Trace counters are for /metrics; the page polls often.
    for (const n of nodes) delete n.telemetry;
    return json({ now: Date.now(), nodes, workers });
  }
  if (parts[0] === "workers" && parts[1]) {
    const name = parts[1];
    if (req.method === "GET" && parts[2] === "versions" && !parts[3]) return json(await env.SYS.workers.versions(name));
    if (req.method === "GET" && parts[2] === "versions" && parts[4] === "code") {
      const code = await env.SYS.workers.code(name, parts[3]);
      return code === null ? json({ error: "not found" }, 404) : new Response(code, { headers: { "content-type": "text/plain; charset=utf-8" } });
    }
    // Writes need a custom header: browsers won't send one cross-site
    // without a CORS preflight, which this worker never approves.
    if (req.method !== "GET" && req.headers.get("x-celeiro-dash") !== "1") return json({ error: "missing x-celeiro-dash header" }, 403);
    if (req.method === "POST" && parts[2] === "rollback") {
      const { version } = await req.json();
      return json(await env.SYS.workers.rollback(name, version));
    }
    if (req.method === "DELETE" && !parts[2]) return json(await env.SYS.workers.delete(name));
  }
  if (req.method === "DELETE" && parts[0] === "nodes" && parts[1]) {
    if (req.headers.get("x-celeiro-dash") !== "1") return json({ error: "missing x-celeiro-dash header" }, 403);
    return json(await env.SYS.nodes.forget(parts[1]));
  }
  return json({ error: "not found" }, 404);
}

export default {
  async fetch(req, env) {
    const url = new URL(req.url);
    if (url.pathname.startsWith("/api/")) {
      try {
        return await api(req, env, url);
      } catch (e) {
        return json({ error: e.message }, e.status ?? 500);
      }
    }
    return new Response(PAGE, { headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } });
  },
};

const PAGE = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>celeiro dashboard</title>
<style>
:root{--bg:#0f1115;--card:#171a21;--line:#262b36;--fg:#e6e8ee;--dim:#8b93a5;--acc:#f6821f;--ok:#3fb950;--bad:#f85149;--warn:#d29922}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.5 system-ui,sans-serif}
main{max-width:1180px;margin:0 auto;padding:28px 20px}
header{display:flex;justify-content:space-between;align-items:baseline;margin-bottom:20px;gap:12px;flex-wrap:wrap}
h1{font-size:20px;margin:0}h1 span{color:var(--acc)}h2{font-size:13px;margin:0 0 10px;color:var(--dim);font-weight:600;text-transform:uppercase;letter-spacing:.06em}
.meta{color:var(--dim);font-size:12px}
.tiles{display:grid;grid-template-columns:repeat(5,minmax(0,1fr));gap:12px;margin-bottom:16px}@media(max-width:800px){.tiles{grid-template-columns:repeat(2,minmax(0,1fr))}}
.tile,.card{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:14px 16px}
.tile b{display:block;font-size:24px;font-variant-numeric:tabular-nums}.tile span{color:var(--dim);font-size:12px}
.card{margin-bottom:16px;overflow-x:auto}
table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}
th{text-align:left;color:var(--dim);font-weight:500;font-size:12px;padding:6px 10px;border-bottom:1px solid var(--line);white-space:nowrap}
td{padding:8px 10px;border-bottom:1px solid var(--line);vertical-align:top}tr:last-child td{border-bottom:0}
td.n,th.n{text-align:right}
.dot{display:inline-block;width:8px;height:8px;border-radius:50%;margin-right:6px;vertical-align:middle}
.up{background:var(--ok)}.down{background:var(--bad)}
.chip{display:inline-block;font-size:11px;padding:1px 7px;border-radius:10px;border:1px solid var(--line);color:var(--dim);margin:0 4px 2px 0;white-space:nowrap}
.chip.sys{border-color:var(--acc);color:var(--acc)}
.chip.label{border-style:dashed}
a{color:var(--acc);text-decoration:none}a:hover{text-decoration:underline}
code{font:12px ui-monospace,monospace;color:var(--dim)}
button{font:inherit;font-size:12px;color:var(--fg);background:#0f1115;border:1px solid var(--line);border-radius:6px;padding:3px 10px;cursor:pointer}
button:hover{border-color:var(--acc)}button.danger:hover{border-color:var(--bad);color:var(--bad)}
.worker{cursor:pointer}.worker:hover td{background:#1b1f27}
.versions td{background:#13161c}
.err{color:var(--bad)}.warn{color:var(--warn)}
#toast{position:fixed;bottom:20px;right:20px;background:var(--card);border:1px solid var(--line);border-radius:8px;padding:10px 14px;display:none}
</style></head><body><main>
<header><h1><span>celeiro</span> dashboard</h1><div class="meta" id="status">loading…</div></header>
<div class="tiles">
  <div class="tile"><b id="t-nodes">–</b><span>nodes up</span></div>
  <div class="tile"><b id="t-workers">–</b><span>workers</span></div>
  <div class="tile"><b id="t-rps">–</b><span>requests / s</span></div>
  <div class="tile"><b id="t-err">–</b><span>5xx rate</span></div>
  <div class="tile"><b id="t-p95">–</b><span>p95 latency</span></div>
</div>
<div class="card"><h2>Nodes</h2><table><thead><tr><th>Node</th><th>Version</th><th class="n">Uptime</th><th class="n">Generation</th><th class="n">Workers</th><th class="n">req/s</th><th class="n">workerd restarts</th><th class="n">Last heartbeat</th><th></th></tr></thead><tbody id="nodes"></tbody></table></div>
<div class="card"><h2>Workers</h2><table><thead><tr><th>Worker</th><th>Hosts</th><th>Bindings</th><th>Version</th><th class="n">req/s</th><th class="n">5xx</th><th class="n">p95</th><th class="n">Total requests</th></tr></thead><tbody id="workers"></tbody></table>
<p class="meta">Click a worker for its versions. Rates are over each node's last heartbeat interval (10 s).</p></div>
<div id="toast"></div>
</main>
<script>
const BUCKETS_MS = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 10000];
let latest = null, open = new Set(), versions = {};
const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const fmt = (n, d = 1) => (n >= 1000 ? (n / 1000).toFixed(1) + "k" : n.toFixed(d));
const dur = (ms) => { const s = Math.max(0, ms / 1000); return s < 60 ? s.toFixed(0) + "s" : s < 3600 ? (s / 60).toFixed(0) + "m" : s < 86400 ? (s / 3600).toFixed(1) + "h" : (s / 86400).toFixed(1) + "d"; };
const ago = (ms) => dur(Date.now() - ms) + " ago";
function toast(msg, bad) { const t = $("toast"); t.textContent = msg; t.className = bad ? "err" : ""; t.style.display = "block"; clearTimeout(t._h); t._h = setTimeout(() => (t.style.display = "none"), 4000); }

// Rates come from each node's last two heartbeats (not from our polls,
// which don't line up with them). A restarted node starts over.
const beats = {}; // node -> { cur, prev }
function track(nodes) {
  for (const n of nodes) {
    const b = (beats[n.node] ??= { cur: null, prev: null });
    if (b.cur && b.cur.updated_ms === n.updated_ms) continue;
    b.prev = b.cur && b.cur.started_ms === n.started_ms ? b.cur : null;
    b.cur = n;
  }
}
function nodeDelta(node, worker) {
  const b = beats[node];
  if (!b?.prev) return null;
  const c = b.cur.workers?.[worker];
  if (!c) return null;
  const o = b.prev.workers?.[worker] ?? { requests: 0, status: [0, 0, 0, 0, 0], latency_buckets: c.latency_buckets.map(() => 0) };
  const secs = (b.cur.updated_ms - b.prev.updated_ms) / 1000;
  return { secs, req: c.requests - o.requests, s5: c.status[4] - o.status[4], buckets: c.latency_buckets.map((x, i) => x - o.latency_buckets[i]) };
}
function p95(buckets) {
  const total = buckets[buckets.length - 1];
  if (!total) return null;
  const i = buckets.findIndex((b) => b >= total * 0.95);
  return i < BUCKETS_MS.length ? BUCKETS_MS[i] : Infinity;
}
const fmtLat = (ms) => (ms == null ? "–" : ms === Infinity ? ">10s" : "≤" + (ms >= 1000 ? ms / 1000 + "s" : ms + "ms"));

function render() {
  const cur = latest;
  if (!cur) return;
  const fresh = cur.nodes.filter((n) => !n.stale);
  const ready = fresh.some((n) => beats[n.node]?.prev);
  const perWorker = {}, perNode = {};
  const tot = { rps: 0, req: 0, s5: 0, buckets: BUCKETS_MS.map(() => 0).concat(0) };
  for (const n of fresh) {
    for (const w of Object.keys(n.workers ?? {})) {
      const d = nodeDelta(n.node, w);
      if (!d || d.secs <= 0) continue;
      const a = (perWorker[w] ??= { rps: 0, req: 0, s5: 0, buckets: tot.buckets.map(() => 0) });
      a.rps += d.req / d.secs; a.req += d.req; a.s5 += d.s5;
      d.buckets.forEach((x, i) => { a.buckets[i] += x; tot.buckets[i] += x; });
      tot.rps += d.req / d.secs; tot.req += d.req; tot.s5 += d.s5;
      perNode[n.node] = (perNode[n.node] ?? 0) + d.req / d.secs;
    }
  }
  const secs = ready ? 1 : 0;
  const rate = (x) => x;
  $("t-nodes").textContent = fresh.length + " / " + cur.nodes.length;
  $("t-workers").textContent = cur.workers.length;
  $("t-rps").textContent = secs ? fmt(tot.rps) : "…";
  $("t-err").textContent = secs ? (tot.req ? ((tot.s5 / tot.req) * 100).toFixed(1) + "%" : "0%") : "…";
  $("t-p95").textContent = secs ? fmtLat(p95(tot.buckets)) : "…";

  $("nodes").innerHTML = cur.nodes.sort((a, b) => a.node.localeCompare(b.node)).map((n) => \`<tr>
    <td><span class="dot \${n.stale ? "down" : "up"}"></span>\${esc(n.node)}</td>
    <td><code>\${esc(n.celeiro_version)}</code></td>
    <td class="n">\${n.stale ? "–" : dur(cur.now - n.started_ms)}</td>
    <td class="n">\${n.generation}</td><td class="n">\${n.workers_loaded}</td>
    <td class="n">\${!n.stale && secs ? fmt(rate(perNode[n.node] ?? 0)) : "–"}</td>
    <td class="n \${n.workerd_restarts ? "warn" : ""}">\${n.workerd_restarts}</td>
    <td class="n \${n.stale ? "err" : ""}">\${dur(n.age_ms)} ago</td>
    <td class="n">\${n.stale ? \`<button class="danger" data-forget="\${esc(n.node)}">Forget</button>\` : ""}</td></tr>\`).join("");

  const port = location.port ? ":" + location.port : "";
  $("workers").innerHTML = cur.workers.map((w) => {
    const a = perWorker[w.name];
    const total = fresh.reduce((s, n) => s + (n.workers?.[w.name]?.requests ?? 0), 0);
    const chips = [
      ...(w.r2_buckets ?? []).map((b) => \`<span class="chip">\${esc(b.binding)} → R2 \${esc(b.bucket)}</span>\`),
      ...(w.kv_namespaces ?? []).map((b) => \`<span class="chip">\${esc(b.binding)} → KV \${esc(b.namespace)}</span>\`),
      ...(w.durable_objects ?? []).map((b) => \`<span class="chip">\${esc(b.binding)} → DO \${esc(b.class)}\${b.worker ? "@" + esc(b.worker) : ""}</span>\`),
      ...(w.d1_databases ?? []).map((b) => \`<span class="chip">\${esc(b.binding)} → D1 \${esc(b.database)}</span>\`),
      ...(w.queues ?? []).map((b) => \`<span class="chip">\${esc(b.binding)} → Queue \${esc(b.queue)}</span>\`),
      ...(w.queue_consumers ?? []).map((c) => \`<span class="chip">consumes \${esc(c.queue)}</span>\`),
      ...(w.crons ?? []).map((c) => \`<span class="chip">cron \${esc(c)}</span>\`),
      ...(w.ratelimits ?? []).map((r) => \`<span class="chip">\${esc(r.binding)} → rate limit \${esc(r.limit)}/\${esc(r.period)}s</span>\`),
      ...(w.workflows ?? []).map((f) => \`<span class="chip">\${esc(f.binding)} → Workflow \${esc(f.name)}</span>\`),
      ...Object.keys(w.vars ?? {}).map((k) => \`<span class="chip">\${esc(k)} → var</span>\`),
      ...(w.secrets?.names ?? []).map((k) => \`<span class="chip">\${esc(k)} → secret</span>\`),
      ...Object.entries(w.labels ?? {}).map(([k, v]) => \`<span class="chip label">\${esc(k)}=\${esc(v)}</span>\`),
      ...(w.sys ? [\`<span class="chip sys">SYS \${esc(w.sys)}</span>\`] : []),
    ].join("");
    const hosts = w.hosts.map((h) => /^[0-9.]+$/.test(h) ? \`<span class="meta">\${esc(h)}</span>\` : \`<a href="http://\${esc(h)}\${port}/" target="_blank">\${esc(h)}</a>\`).join("<br>");
    const row = \`<tr class="worker" data-worker="\${esc(w.name)}"><td><b>\${esc(w.name)}</b></td><td>\${hosts}</td><td>\${chips || '<span class="meta">none</span>'}</td>
      <td><code>\${esc(w.version.slice(0, 8))}</code><div class="meta">\${esc(w.compatibility_date)}</div></td>
      <td class="n">\${a && secs ? fmt(a.rps) : secs ? "0.0" : "…"}</td>
      <td class="n \${a?.s5 ? "err" : ""}">\${a?.req ? ((a.s5 / a.req) * 100).toFixed(1) + "%" : "–"}</td>
      <td class="n">\${a ? fmtLat(p95(a.buckets)) : "–"}</td><td class="n">\${total.toLocaleString()}</td></tr>\`;
    if (!open.has(w.name)) return row;
    const vs = versions[w.name];
    const inner = !vs ? '<span class="meta">loading…</span>' : \`<table>\${vs.map((v) => \`<tr>
      <td><code>\${esc(v.id)}</code> \${v.live ? '<span class="chip sys">live</span>' : ""}</td>
      <td class="meta">\${v.created_ms ? new Date(v.created_ms).toLocaleString() + " · " + ago(v.created_ms) : ""}</td>
      <td><a href="/api/workers/\${encodeURIComponent(w.name)}/versions/\${encodeURIComponent(v.id)}/code" target="_blank">source</a></td>
      <td class="n">\${v.live ? "" : \`<button data-rollback="\${esc(w.name)}" data-version="\${esc(v.id)}">Make live</button>\`}</td></tr>\`).join("")}</table>
      <div style="margin-top:10px"><button class="danger" data-delete="\${esc(w.name)}">Undeploy \${esc(w.name)}</button> <span class="meta">stops serving it on every node; versions stay stored</span></div>\`;
    return row + \`<tr class="versions"><td colspan="8">\${inner}</td></tr>\`;
  }).join("");
  $("status").textContent = "updated " + new Date(cur.now).toLocaleTimeString();
}

async function loadVersions(name) {
  versions[name] = await (await fetch("/api/workers/" + encodeURIComponent(name) + "/versions")).json();
  render();
}
async function act(method, path, body) {
  const r = await fetch(path, { method, headers: { "content-type": "application/json", "x-celeiro-dash": "1" }, body: body && JSON.stringify(body) });
  const data = await r.json();
  if (!r.ok) throw new Error(data.error ?? r.status);
  return data;
}

document.addEventListener("click", async (e) => {
  const t = e.target.closest("[data-rollback],[data-delete],[data-forget],.worker");
  if (!t) return;
  try {
    if (t.dataset.rollback) {
      await act("POST", "/api/workers/" + encodeURIComponent(t.dataset.rollback) + "/rollback", { version: t.dataset.version });
      toast("Version " + t.dataset.version.slice(0, 8) + " is live; nodes pick it up within seconds");
      await loadVersions(t.dataset.rollback); await poll();
    } else if (t.dataset.delete) {
      if (!confirm("Undeploy " + t.dataset.delete + " from every node?")) return;
      await act("DELETE", "/api/workers/" + encodeURIComponent(t.dataset.delete));
      open.delete(t.dataset.delete); toast("Undeployed " + t.dataset.delete); await poll();
    } else if (t.dataset.forget) {
      await act("DELETE", "/api/nodes/" + encodeURIComponent(t.dataset.forget)); toast("Forgot " + t.dataset.forget); await poll();
    } else if (t.dataset.worker) {
      const n = t.dataset.worker;
      if (open.has(n)) open.delete(n); else { open.add(n); loadVersions(n); }
      render();
    }
  } catch (err) { toast(err.message, true); }
});

async function poll() {
  try {
    const cur = await (await fetch("/api/state")).json();
    if (cur.error) throw new Error(cur.error);
    track(cur.nodes); latest = cur;
    render();
  } catch (err) { $("status").textContent = "error: " + err.message; }
}
poll(); setInterval(() => poll(), 5000);
</script></body></html>`;
