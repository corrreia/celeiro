// cellar demo: one page showing which node served you, a guestbook in KV
// and file uploads in R2. Deploy with
//   cellar deploy examples/demo/worker.js --name demo --host demo.cellar.example.com --host <node-ip> ... \
//     --kv KV=demo --r2 FILES=demo-files

const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const fmtSize = (n) => (n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1048576).toFixed(1)} MB`);
const ago = (ms) => {
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  return s < 60 ? `${s}s ago` : s < 3600 ? `${Math.round(s / 60)}m ago` : s < 86400 ? `${Math.round(s / 3600)}h ago` : `${Math.round(s / 86400)}d ago`;
};

async function page(req, env) {
  const node = req.headers.get("cf-cellar-node") ?? "unknown";
  const t0 = Date.now();
  const visits = Number((await env.KV.get("visits")) ?? 0) + 1;
  await env.KV.put("visits", String(visits));
  const nodeHits = Number((await env.KV.get(`hits/${node}`)) ?? 0) + 1;
  await env.KV.put(`hits/${node}`, String(nodeHits), { metadata: { last: Date.now() } });

  const [msgs, hits, files] = await Promise.all([
    env.KV.list({ prefix: "msg/" }),
    env.KV.list({ prefix: "hits/" }),
    env.FILES.list({ include: ["httpMetadata", "customMetadata"] }),
  ]);
  const messages = msgs.keys.slice(-20).reverse();
  const storageMs = Date.now() - t0;
  const host = new URL(req.url).host;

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
.stats{display:flex;gap:28px}.stat b{display:block;font-size:24px}.stat span{color:var(--dim);font-size:13px}
ul{list-style:none;padding:0;margin:0}li{padding:8px 0;border-top:1px solid var(--line)}li:first-child{border-top:0}
.meta{color:var(--dim);font-size:12px}a{color:var(--acc)}
input,button{font:inherit;color:var(--fg);background:#0f1115;border:1px solid var(--line);border-radius:6px;padding:8px 10px}
button{background:var(--acc);border-color:var(--acc);color:#111;font-weight:600;cursor:pointer}
form{display:flex;gap:8px;margin-top:12px}form input[type=text]{flex:1}
.bar{height:8px;background:var(--acc);border-radius:4px}
.nodes a{margin-right:12px}
</style></head><body><main>
<div class="hero"><div><h1>cellar</h1><div class="meta">self-hosted Workers on workerd + S3 · this page is a Worker</div></div>
<div style="text-align:right"><div class="meta">served by</div><div class="node">${esc(node)}</div></div></div>

<div class="card" style="margin-bottom:16px"><div class="stats">
<div class="stat"><b>${visits}</b><span>total visits (KV)</span></div>
<div class="stat"><b>${files.objects.length}</b><span>files (R2)</span></div>
<div class="stat"><b>${messages.length}</b><span>messages (KV)</span></div>
<div class="stat"><b>${storageMs} ms</b><span>storage time for this page</span></div>
</div></div>

<div class="grid">
<div class="card"><h2>Guestbook · KV</h2>
<form method="post" action="/msg"><input type="text" name="text" maxlength="200" placeholder="Say hi…" required><button>Post</button></form>
<ul style="margin-top:12px">${messages.map((m) => `<li>${esc(m.metadata?.text ?? "")}<div class="meta">via ${esc(m.metadata?.node ?? "?")} · ${ago(m.metadata?.at ?? 0)}</div></li>`).join("") || '<li class="meta">No messages yet.</li>'}</ul></div>

<div class="card"><h2>Files · R2</h2>
<form method="post" action="/upload" enctype="multipart/form-data"><input type="file" name="file" required><button>Upload</button></form>
<ul style="margin-top:12px">${files.objects.map((o) => `<li><a href="/files/${encodeURIComponent(o.key)}">${esc(o.key)}</a><div class="meta">${fmtSize(o.size)} · ${esc(o.httpMetadata?.contentType ?? "")} · via ${esc(o.customMetadata?.node ?? "?")} · ${ago(o.uploaded.getTime())}</div></li>`).join("") || '<li class="meta">No files yet.</li>'}</ul></div>

<div class="card"><h2>Requests per node</h2>
<ul>${hits.keys.map((k) => {
      const n = k.name.slice(5);
      return `<li>${esc(n)}${n === node ? " ← you" : ""}<div class="meta">last ${ago(k.metadata?.last ?? 0)}</div></li>`;
    }).join("")}</ul></div>

<div class="card"><h2>Try another node</h2>
<p class="meta">Every node is identical and serves the same data from S3. Same page, different machine:</p>
<div class="nodes">${(env.NODES ?? []).map((ip) => `<a href="http://${ip}:8080/">${ip}</a>`).join("")}</div>
<p class="meta" style="margin-top:14px">You're on <b>${esc(host)}</b>. JSON: <a href="/api/status">/api/status</a></p></div>
</div></main></body></html>`,
    { headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } },
  );
}

export default {
  async fetch(req, env) {
    // Node list for the "try another node" links, from the deploy's hosts.
    env = { ...env, NODES: ["10.10.0.102", "10.10.0.203", "10.10.0.185", "10.10.0.190"] };
    const url = new URL(req.url);
    const node = req.headers.get("cf-cellar-node") ?? "unknown";

    if (req.method === "POST" && url.pathname === "/msg") {
      const text = String((await req.formData()).get("text") ?? "").slice(0, 200).trim();
      if (text) {
        const at = Date.now();
        await env.KV.put(`msg/${String(at).padStart(15, "0")}-${crypto.randomUUID().slice(0, 8)}`, text, { metadata: { text, node, at } });
      }
      return Response.redirect(new URL("/", url), 303);
    }
    if (req.method === "POST" && url.pathname === "/upload") {
      const file = (await req.formData()).get("file");
      if (file && typeof file === "object" && file.size > 0) {
        await env.FILES.put(file.name.replace(/[/\\]/g, "_").slice(0, 200), file, {
          httpMetadata: { contentType: file.type || "application/octet-stream" },
          customMetadata: { node },
        });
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
      return Response.json({ node, visits: Number(await env.KV.get("visits")), files: (await env.FILES.list()).objects.length });
    }
    return page(req, env);
  },
};
