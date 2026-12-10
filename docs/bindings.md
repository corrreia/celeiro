# Bindings, vars and secrets

A worker is described by its `wrangler.jsonc`, the same file `wrangler` and
workerd read, so one project runs on all three unchanged:

```jsonc
{
  "name": "app",
  "main": "src/index.js",
  "no_bundle": true,                    // celeiro uploads main as one module
  "compatibility_date": "2026-12-01",
  "routes": [{ "pattern": "app.example.com", "custom_domain": true }],
  "vars": { "MODE": "production", "LIMITS": { "max": 10 } },
  "r2_buckets": [{ "binding": "FILES", "bucket_name": "photos" }],
  "kv_namespaces": [{ "binding": "CACHE", "id": "sessions" }],
  "d1_databases": [{ "binding": "DB", "database_name": "main", "database_id": "main" }],
  "durable_objects": { "bindings": [
    { "name": "ROOMS", "class_name": "ChatRoom" },
    { "name": "USERS", "class_name": "User", "script_name": "accounts" }  // another worker's class
  ] },
  "queues": {
    "producers": [{ "binding": "JOBS", "queue": "jobs" }],
    "consumers": [{ "queue": "jobs", "max_batch_size": 10 }]
  },
  "triggers": { "crons": ["*/5 * * * *"] },
  "ratelimits": [{ "name": "LIMITER", "namespace_id": "api", "simple": { "limit": 100, "period": 60 } }],
  "workflows": [{ "binding": "SIGNUP", "name": "signup", "class_name": "SignupFlow" }]
}
```

```sh
celeiro deploy                          # reads ./wrangler.jsonc
celeiro deploy -c path/to/project --host app.internal --label owner=42
printf %s "$TOKEN" | celeiro secret put API_TOKEN --name app
```

Field by field, the config means what it means to workerd
(`crates/celeiro-storage/src/wrangler.rs` says where celeiro differs): a KV
namespace is its `id`, an R2 bucket its `bucket_name`, a D1 database its
`database_id`, each falling back to the binding name. Settings for deploys to
Cloudflare (`observability`, `account_id`, ...) are ignored with a warning;
unknown fields are errors. Hosts come from `--host` and from `routes` entries
that are custom domains or bare hostnames. Not supported yet: `assets`,
`secrets_store_secrets`, `exports`, environments (`env`), wrangler.toml, and
bundling: `main` is uploaded as one ES module, as with `"no_bundle": true`
(celeiro warns when a config leaves it out).

**Vars** are part of a version, as on Cloudflare: strings become text
bindings, anything else JSON. **Secrets** belong to the worker, not a version:
deploys and rollbacks keep them, `celeiro secret put` (or SYS) changes them
without a deploy, and every node restarts the worker's generation with the new
value. Their values are kept in the bucket at `secrets/<worker>/`, never in a
manifest, and reach workerd through its environment, never its config file.
Whoever can read the bucket can read them, as they can the code.

Each is the real Cloudflare API. R2 buckets, KV namespaces, D1 databases and
queues are shared by name across workers. Differences worth knowing:

- **Durable Objects:** a node that stops hands its objects to peers first. A
  node that *crashes* leaves them unreachable until its 20 s lease expires;
  calls fail fast with a `retryable` error meanwhile (see `examples/demo`).
- **KV** caches reads on each node for `cacheTtl` (default 60 s), like
  Cloudflare: a write is seen at once on the node that made it, elsewhere
  within the TTL.
- **R2** objects are plain objects at `workerd/services/r2/<bucket>/<key>`,
  readable with any S3 tool. On an S3 store, `complete()` needs its parts in
  ascending order.
- **D1:** one transaction per call; `BEGIN`/`SAVEPOINT`/`ATTACH` are refused,
  as on D1.
- **Queues:** at least once, with retries, delays and dead letter queues.
- **Cron** fires once per occurrence, however many nodes run.
- **Workflows** survive restarts and node failures: completed steps are not
  run again and sleeps keep their deadline. Names are unique in the cluster;
  `schedules` and another worker's Workflow (`script_name`) are not supported,
  as in workerd.
- **Rate limits** count in memory on each node, like Cloudflare's per
  location: with N nodes, a key can get up to N × `limit` calls per period.
- Rate limits and Workflows are called over JS RPC: compatibility date
  2024-04-03 or later.

Smoke tests of a cluster's R2 and KV (workerd's bindings, wired by celeiro):
`examples/r2-test` and `examples/kv-test` (see headers).

