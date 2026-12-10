# SYS: celeiro's own API, for system Workers

The dashboard is an ordinary Worker. What makes them special is a
`sys` grant, which only the CLI, with the bucket's credentials, can give:

```sh
celeiro deploy -c system/dash --host dash.celeiro.example.com --sys admin
```

A granted Worker gets `env.SYS`, a native workerd wrapped binding:

```js
await env.SYS.workers.list()                 // live manifests
await env.SYS.workers.versions("demo")       // [{ id, created_ms, main_module, live }]
await env.SYS.workers.code("demo", version)
await env.SYS.workers.secrets.list("demo")   // names only: no grant can read a value
await env.SYS.nodes.list()                   // heartbeats + counters of every node
await env.SYS.inventory()                    // bucket usage per database, namespace, bucket, class
// admin only:
await env.SYS.workers.deploy("demo", {
  code, hosts: ["demo.example.com"],
  config: { compatibility_date: "2026-12-01", kv_namespaces: [{ binding: "KV", id: "demo" }] },
})                                           // config: the worker's wrangler.jsonc, as an object
await env.SYS.workers.secrets.put("demo", "API_KEY", "…")
await env.SYS.workers.secrets.delete("demo", "API_KEY")
await env.SYS.workers.rollback("demo", version)
await env.SYS.workers.delete("demo")

// raw HTTP, like a service binding (no JSON parsing, no throwing):
const res = await env.SYS.fetch("/workers/demo/versions")
```

Under the hood `env.SYS` is a workerd `wrapped` binding around a `service`
binding to celeiro's unix socket; every method is one plain HTTP/JSON request
(`GET /workers`, `PUT /workers/<name>`, `POST /workers/<name>/rollback`,
`GET /nodes`, … — see `crates/celeiro-sys/src/api.rs`).

- Workers without a grant have no `env.SYS`. A `read` grant is wired to a
  socket that refuses writes.
- Deploys made through SYS keep the target Worker's existing grant and can
  never add one, so an admin Worker can't mint new admin Workers.
- Each node writes `nodes/<node>.json` (health + per-Worker request counts
  and latency histogram) every 10 s. That's what `nodes.list()`, `/metrics`
  and the dashboard read: no node talks to another.
- The dashboard has no login yet. Keep it on a trusted network.
