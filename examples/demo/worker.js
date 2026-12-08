// cellar demo: one page using every binding. A Durable Object counts visits,
// D1 holds the guestbook, R2 the uploads, a queue checksums each upload into
// D1, and a cron job leaves a note in KV. Deploy with
//   cellar deploy examples/demo/worker.js --name demo --host demo.cellar.example.com --host <node-ip> ... \
//     --do VISITS=Visits --d1 DB=demo --r2 FILES=demo-files --kv KV=demo \
//     --queue UPLOADS=demo-uploads --consume demo-uploads --cron "* * * * *"

import { DurableObject } from "cloudflare:workers";

/** One object counts every visit: strongly consistent, wherever it runs. */
export class Visits extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS hits (node TEXT PRIMARY KEY, count INTEGER, last INTEGER)");
  }
  hit(node) {
    this.ctx.storage.sql.exec(
      "INSERT INTO hits VALUES (?, 1, ?) ON CONFLICT(node) DO UPDATE SET count = count + 1, last = excluded.last",
      node, Date.now());
    return this.ctx.storage.sql.exec("SELECT node, count, last FROM hits ORDER BY node").toArray();
  }
}

/**
 * A Durable Object call can fail once while the object moves between
 * instances (a deploy, a node stopping); the error says so with
 * `retryable`, and the stub's next call finds the object. Same on Cloudflare.
 */
async function hit(env, node) {
  for (let attempt = 0; ; attempt++) {
    try {
      return await env.VISITS.getByName("all").hit(node);
    } catch (e) {
      if (!e.retryable || attempt >= 2) throw e;
    }
  }
}

const SCHEMA = [
  "CREATE TABLE IF NOT EXISTS messages (id INTEGER PRIMARY KEY, text TEXT NOT NULL, node TEXT, at INTEGER)",
  "CREATE TABLE IF NOT EXISTS checksums (key TEXT PRIMARY KEY, sha256 TEXT, size INTEGER, at INTEGER)",
];

const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const fmtSize = (n) => (n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1048576).toFixed(1)} MB`);
const ago = (ms) => {
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  return s < 60 ? `${s}s ago` : s < 3600 ? `${Math.round(s / 60)}m ago` : s < 86400 ? `${Math.round(s / 3600)}h ago` : `${Math.round(s / 86400)}d ago`;
};

async function page(req, env) {
  const node = req.headers.get("cf-cellar-node") ?? "unknown";
  const t0 = Date.now();
  await env.DB.batch(SCHEMA.map((q) => env.DB.prepare(q)));
  const [hits, msgs, sums, files, cron] = await Promise.all([
    hit(env, node),
    env.DB.prepare("SELECT text, node, at FROM messages ORDER BY id DESC LIMIT 20").all(),
    env.DB.prepare("SELECT key, sha256 FROM checksums").all(),
    env.FILES.list({ include: ["httpMetadata", "customMetadata"] }),
    env.KV.get("cron", "json"),
  ]);
  const storageMs = Date.now() - t0;
  const visits = hits.reduce((n, h) => n + h.count, 0);
  const sha = Object.fromEntries(sums.results.map((r) => [r.key, r.sha256]));
  const host = new URL(req.url).host;
  const messages = msgs.results;

  return new Response(
    `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>cellar · ${esc(node)}</title>
<style>
:root{--bg:#0f1115;--card:#171a21;--line:#262b36;--fg:#e6e8ee;--dim:#8b93a5;--acc:#f6821f}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg);font:15px/1.5 system-ui,sans-serif}
main{max-width:860px;margin:0 auto;padding:32px 20px}
h1{font-size:22px;margin:0}h2{font-size:15px;margin:0 0 12px;color:var(--dim);font-weight:600;text-transform:uppercase;letter-spacing:.06em}
.hero{display:flex;justify-content:space-between;align-items:center;gap:16px;margin-bottom:24px;flex-wrap:wrap}
.node{font-size:34px;font-weight:700;color:var(--acc)}
.grid{display:grid;grid-template-columns:minmax(0,1fr) minmax(0,1fr);gap:16px}form input{min-width:0}@media(max-width:700px){.grid{grid-template-columns:1fr}}
.card{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:18px}
.stats{display:flex;gap:28px;flex-wrap:wrap}.stat b{display:block;font-size:24px}.stat span{color:var(--dim);font-size:13px}
ul{list-style:none;padding:0;margin:0}li{padding:8px 0;border-top:1px solid var(--line)}li:first-child{border-top:0}
.meta{color:var(--dim);font-size:12px}a{color:var(--acc)}code{font-size:12px;color:var(--dim)}
input,button{font:inherit;color:var(--fg);background:#0f1115;border:1px solid var(--line);border-radius:6px;padding:8px 10px}
button{background:var(--acc);border-color:var(--acc);color:#111;font-weight:600;cursor:pointer}
form{display:flex;gap:8px;margin-top:12px}form input[type=text]{flex:1}
.nodes a{margin-right:12px}
</style></head><body><main>
<div class="hero"><div><h1>cellar</h1><div class="meta">self-hosted Workers on workerd + S3 · this page is a Worker</div></div>
<div style="text-align:right"><div class="meta">served by</div><div class="node">${esc(node)}</div></div></div>

<div class="card" style="margin-bottom:16px"><div class="stats">
<div class="stat"><b>${visits}</b><span>visits (Durable Object)</span></div>
<div class="stat"><b>${files.objects.length}</b><span>files (R2)</span></div>
<div class="stat"><b>${messages.length}</b><span>messages (D1)</span></div>
<div class="stat"><b>${cron ? ago(cron.at) : "not yet"}</b><span>last cron run (KV)</span></div>
<div class="stat"><b>${storageMs} ms</b><span>storage time for this page</span></div>
</div></div>

<div class="grid">
<div class="card"><h2>Guestbook · D1</h2>
<form method="post" action="/msg"><input type="text" name="text" maxlength="200" placeholder="Say hi…" required><button>Post</button></form>
<ul style="margin-top:12px">${messages.map((m) => `<li>${esc(m.text)}<div class="meta">via ${esc(m.node ?? "?")} · ${ago(m.at)}</div></li>`).join("") || '<li class="meta">No messages yet.</li>'}</ul></div>

<div class="card"><h2>Files · R2 + Queue</h2>
<form method="post" action="/upload" enctype="multipart/form-data"><input type="file" name="file" required><button>Upload</button></form>
<ul style="margin-top:12px">${files.objects.map((o) => `<li><a href="/files/${encodeURIComponent(o.key)}">${esc(o.key)}</a><div class="meta">${fmtSize(o.size)} · via ${esc(o.customMetadata?.node ?? "?")} · ${ago(o.uploaded.getTime())}</div><code>${sha[o.key] ? "sha256 " + esc(sha[o.key].slice(0, 16)) + "… (queue consumer)" : "checksum queued…"}</code></li>`).join("") || '<li class="meta">No files yet.</li>'}</ul></div>

<div class="card"><h2>Visits per node · Durable Object</h2>
<ul>${hits.map((h) => `<li>${esc(h.node)}${h.node === node ? " ← you" : ""} · <b>${h.count}</b><div class="meta">last ${ago(h.last)}</div></li>`).join("")}</ul></div>

<div class="card"><h2>Try another node</h2>
<p class="meta">Every node is identical. The Durable Object runs on one of them; the others forward to it. Same page, different machine:</p>
<div class="nodes">${(env.NODES ?? []).map((ip) => `<a href="http://${ip}:8080/">${ip}</a>`).join("")}</div>
<p class="meta" style="margin-top:14px">You're on <b>${esc(host)}</b>. JSON: <a href="/api/status">/api/status</a></p></div>
</div></main></body></html>`,
    { headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } },
  );
}

async function route(req, env) {
  // Node list for the "try another node" links, from the deploy's hosts.
  env = { ...env, NODES: ["10.10.0.102", "10.10.0.203", "10.10.0.185", "10.10.0.190"] };
  const url = new URL(req.url);
  const node = req.headers.get("cf-cellar-node") ?? "unknown";

  if (req.method === "POST" && url.pathname === "/msg") {
    const text = String((await req.formData()).get("text") ?? "").slice(0, 200).trim();
    if (text) {
      await env.DB.batch(SCHEMA.map((q) => env.DB.prepare(q)));
      await env.DB.prepare("INSERT INTO messages (text, node, at) VALUES (?, ?, ?)").bind(text, node, Date.now()).run();
    }
    return Response.redirect(new URL("/", url), 303);
  }
  if (req.method === "POST" && url.pathname === "/upload") {
    const file = (await req.formData()).get("file");
    if (file && typeof file === "object" && file.size > 0) {
      const key = file.name.replace(/[/\\]/g, "_").slice(0, 200);
      await env.FILES.put(key, file, {
        httpMetadata: { contentType: file.type || "application/octet-stream" },
        customMetadata: { node },
      });
      await env.UPLOADS.send({ key });
    }
    return Response.redirect(new URL("/", url), 303);
  }
  if (url.pathname.startsWith("/files/")) {
    const obj = await env.FILES.get(decodeURIComponent(url.pathname.slice(7)), { range: req.headers });
    if (!obj) return new Response("not found", { status: 404 });
    const headers = new Headers({ etag: obj.httpEtag });
    obj.writeHttpMetadata(headers);
    return new Response(obj.body, { headers });
  }
  if (url.pathname === "/api/status") {
    const hits = await hit(env, node);
    return Response.json({ node, visits: hits.reduce((n, h) => n + h.count, 0), files: (await env.FILES.list()).objects.length, cron: await env.KV.get("cron", "json") });
  }
  return page(req, env);
}

export default {
  async fetch(req, env) {
    try {
      return await route(req, env);
    } catch (e) {
      // A Durable Object on a node that just died is unreachable until its
      // lease runs out (about 20 s) and another node takes it over.
      return Response.json({ error: String(e?.message ?? e), retryable: !!e?.retryable }, { status: 503, headers: { "retry-after": "5" } });
    }
  },

  // Each upload's checksum, computed off the request path.
  async queue(batch, env) {
    await env.DB.batch(SCHEMA.map((q) => env.DB.prepare(q)));
    for (const msg of batch.messages) {
      const obj = await env.FILES.get(msg.body.key);
      if (!obj) { msg.ack(); continue; }
      const digest = await crypto.subtle.digest("SHA-256", await obj.arrayBuffer());
      const hex = [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
      await env.DB.prepare("INSERT OR REPLACE INTO checksums VALUES (?, ?, ?, ?)").bind(msg.body.key, hex, obj.size, Date.now()).run();
      msg.ack();
    }
  },

  async scheduled(event, env) {
    await env.KV.put("cron", JSON.stringify({ at: event.scheduledTime, cron: event.cron }));
  },
};
