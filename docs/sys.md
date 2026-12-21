# SYS

celeiro's API for system Workers: the [API](api.md) people sign in to is
one, with an `admin` grant, and the dashboard reads the nodes' heartbeats
with a `read` one. A Worker gets it through a `sys` grant, which only the
node-side CLI, with the bucket's credentials, can give:

```sh
celeirod system install api          # built, from the release; kept up to date
# or a Worker of yours:
celeirod deploy -c ops --sys admin   # or --sys read
```

A granted Worker gets `env.SYS`, a workerd `wrapped` binding:

```js
await env.SYS.workers.list()                 // live manifests
await env.SYS.workers.versions("demo")       // [{ id, created_ms, main_module, live }]
await env.SYS.workers.code("demo", version)
await env.SYS.workers.secrets.list("demo")   // names only: no grant can read a value
await env.SYS.nodes.list()                   // heartbeats + counters of every node
await env.SYS.updates.get()                  // { settings, workerd, celeiro, system }: what the cluster runs and moves to
await env.SYS.inventory()                    // bucket usage per database, namespace, bucket, class
await env.SYS.settings.get()                 // the cluster's settings: { otlp: { endpoint, …, headers: [names] } }
await env.SYS.hyperdrive.list()              // Hyperdrive configs, never their passwords
await env.SYS.mtls.list()                    // mTLS certificates, never their keys
await env.SYS.analytics.datasets()           // [{ name, count, first, last }]
await env.SYS.analytics.query("SELECT blob1, count() AS n FROM hits GROUP BY blob1")
                                             // Cloudflare's Analytics Engine SQL: { meta, data, rows }, or text for FORMAT JSONEachRow/TabSeparated
// admin only:
await env.SYS.workers.deploy("demo", {
  code, hosts: ["demo.example.com"],
  config: { compatibility_date: "2026-12-01", kv_namespaces: [{ binding: "KV", id: "demo" }] },
})                                           // config: the worker's wrangler.jsonc, as an object
await env.SYS.workers.secrets.put("demo", "API_KEY", "…")
await env.SYS.workers.secrets.delete("demo", "API_KEY")
await env.SYS.workers.vars.put("demo", "LIMIT", 5)      // a new version, the live one with LIMIT = 5
await env.SYS.workers.vars.delete("demo", "LIMIT")      // a new version without it
await env.SYS.hyperdrive.put("shop", { connection_string: "postgres://app:…@db.example.com:5432/shop" })
await env.SYS.hyperdrive.delete("shop")                 // 409 while a worker binds it
await env.SYS.mtls.put("partner", { certificate: pem, private_key: keyPem })
await env.SYS.mtls.delete("partner")
await env.SYS.settings.put({ otlp: { endpoint: "https://otel.example.com:4318" },
                             otlp_headers: { authorization: "Bearer …" } })  // sealed, never read back
await env.SYS.workers.rollback("demo", version)
await env.SYS.workers.delete("demo")

// raw HTTP, like a service binding (no JSON parsing, no throwing):
const res = await env.SYS.fetch("/workers/demo/versions")
```

`env.SYS` wraps a `service` binding to celeiro's unix socket; each method is
one HTTP/JSON request
(`GET /workers`, `PUT /workers/<name>`, `POST /workers/<name>/rollback`,
`GET /nodes`, … — see `crates/celeiro-node/src/sys/api.rs`).

`PUT /workers/<name>` also takes `multipart/form-data`, as Cloudflare takes
a script upload: a project's files, not one module. A `metadata` part
(JSON: `main_module`, `config`, `hosts`, `labels`, `create`), a part per
module named by its path, and parts named `assets` with each file's path as
the filename. Modules get their kind from the config's `rules` and
wrangler's defaults, as under `"no_bundle": true`; `_headers`, `_redirects`
and `.assetsignore` are read as `celeirod deploy` reads them. It is what
[the API](api.md) hands its uploads to, through `env.SYS.fetch`.

- Workers without a grant have no `env.SYS`. A `read` grant is wired to a
  socket that refuses writes.
- Deploys made through SYS keep the target Worker's existing grant and can
  never add one, so an admin Worker can't mint new admin Workers.
- Each node writes `nodes/<node>.json` (health, per-Worker request counts and
  latency histogram) every 10 s. `nodes.list()`, the cluster's metrics and the dashboard
  read these; nodes do not query each other.
- SYS has no users: whoever holds a grant may do all it allows. People, and what each may do, are the [API](api.md)'s.
