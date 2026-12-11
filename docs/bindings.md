# Bindings, vars and secrets

A worker is described by its `wrangler.jsonc`, the file wrangler and workerd
read. The same project runs on all three:

```jsonc
{
  "name": "app",
  "main": "src/index.ts",               // bundled with esbuild, as wrangler does
  "build": { "command": "npm run build" },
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
  "workflows": [{ "binding": "SIGNUP", "name": "signup", "class_name": "SignupFlow" }],
  "services": [{ "binding": "API", "service": "backend", "entrypoint": "Api", "props": { "tenant": 7 } }],
  "worker_loaders": [{ "binding": "LOADER" }],
  "version_metadata": { "binding": "VERSION" },
  "migrations": [{ "tag": "v1", "new_sqlite_classes": ["Session"] }],  // or "exports"
  "assets": { "directory": "dist", "binding": "ASSETS", "not_found_handling": "single-page-application" }
}
```

```sh
celeiro deploy                          # reads ./wrangler.jsonc
celeiro deploy -c path/to/project --host app.internal --label owner=42
printf %s "$TOKEN" | celeiro secret put API_TOKEN --name app
```

Each field means what it means to workerd
(`crates/celeiro-storage/src/wrangler/` lists where celeiro differs): a KV
namespace is its `id`, an R2 bucket its `bucket_name`, a D1 database its
`database_id`, each falling back to the binding name. Settings for deploys to
Cloudflare (`observability`, `account_id`, ...) are ignored with a warning;
unknown fields are errors. Hosts come from `--host` and from `routes` entries
that are custom domains or bare hostnames; a worker with none is reached only
through service bindings. Not supported yet: environments (`env`) and
`wrangler.toml`. Not supported: the Secrets Store (below).

`celeiro deploy` builds like wrangler: it runs `build.command`, then bundles
`main` with esbuild and the flags workerd's own reader uses (`minify` is
honoured). esbuild is `$WORKERD_ESBUILD`, else the project's
`node_modules/.bin/esbuild`, else `esbuild` on `PATH`. `rules` by extension
(`**/*.txt`) pick esbuild's loader. `"no_bundle": true`
uploads `main` as is. `.wasm` imports become modules beside the bundle.
`assets` are uploaded with the version and served by workerd's assets service
(`_headers`, `_redirects` and `.assetsignore` included); each node keeps a
local copy per version. `build` and `assets` need the project's files, so SYS
deploys refuse them.

- **Service bindings** name a deployed worker (or the worker itself), with an
  optional `entrypoint` and `props`; a deploy fails if the target is missing.
  If it is deleted later, nodes drop the binding with a warning.
- **Durable Object classes** come from `migrations` or `exports`, so a class
  without a binding is reachable through `ctx.exports`. A renamed class keeps
  its objects; a class re-created under a deleted name starts empty, as
  workerd keys them.
- **`version_metadata`** is a JSON binding with the version's `id`, an empty
  `tag` and its `timestamp`.

Vars are part of a version, as on Cloudflare: strings become text bindings,
anything else JSON. Secrets belong to the worker, not a version:
deploys and rollbacks keep them, `celeiro secret put` (or SYS) changes them
without a deploy, and every node restarts the worker's generation with the new
value. Their values are kept in the bucket at `secrets/<worker>/`, never in a
manifest, and reach workerd through its environment, never its config file.
Two workers can each have a `TOKEN` of their own.

Secrets are sealed at rest: their values sit in the bucket sealed with
AES-256-GCM under the cluster's data key, at `secrets/key.json`, itself sealed
by a master key that never leaves the KMS `CELEIRO_KMS` names
([running](running.md#secrets)). Reading a secret takes the bucket and the KMS:
a copy of the bucket alone holds none. Each value is sealed with the worker it
belongs to, so one moved to another worker does not open. A node unseals the
data key once and keeps it in memory; whoever runs `celeiro secret put` needs
the same KMS access as a node. A worker whose secrets do not open runs with
them `null` and the node logs an error; `celeiro secret put` starts them over.
Secrets written before sealing are read as they are, with a warning, and
sealed by their next change (the clear copy goes at the change after that).

The Secrets Store (`secrets_store_secrets`) is probably never going to be
supported by celeiro: workerd gives a secret name one value in every store, so
in a cluster shared by many owners any worker could read another's by naming
it. Set a secret shared by several workers on each.

## Differences from Cloudflare

Every binding is workerd's implementation of the Cloudflare API. R2 buckets,
KV namespaces, D1 databases and queues are shared by name across workers.

- **Durable Objects:** a node that stops hands its objects to peers first;
  calls to an object that is moving fail at once. A node that crashes leaves
  its objects unreachable until its 20 s lease expires; meanwhile calls hang
  5–10 s and fail ([results](results.md#failover)).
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

Smoke tests for a cluster's R2 and KV: `examples/r2-test` and
`examples/kv-test` (usage in their headers).

