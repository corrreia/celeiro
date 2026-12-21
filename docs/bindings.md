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
celeirod deploy                          # reads ./wrangler.jsonc
celeirod deploy -c path/to/project --host app.internal --label owner=42
printf %s "$TOKEN" | celeirod secret put API_TOKEN --name app
```

Each field means what it means to workerd
(`crates/celeiro-storage/src/wrangler/` lists where celeiro differs): a KV
namespace is its `id`, an R2 bucket its `bucket_name`, a D1 database its
`database_id`, each falling back to the binding name. Settings for deploys to
Cloudflare are ignored with a warning: `observability`, `account_id`,
`workers_dev`, `preview_urls`, `upload_source_maps` and `logpush`, as workerd
ignores them, and `placement`, `limits` and `cache`, which choose where
Cloudflare runs the Worker, its CPU limit and its edge cache. So are
environments (`env`): the top-level settings are deployed, as by `wrangler
deploy` without `--env`. Any other field celeiro does not read is an error,
unless it is empty: wrangler's normalized config lists every binding, most as
`[]`. So a binding workerd has no implementation of (`ai`,
`vectorize`, `send_email`, `images`, ...) is
refused at deploy rather than left to fail when the Worker uses it.
`secrets.required` names the secrets the Worker needs: a deploy warns about
those not set. Hosts come from `--host` and from `routes` entries that are
custom domains or bare hostnames; a worker with none is reached only through
service bindings. Not supported yet: `wrangler.toml`. Not supported: the
Secrets Store (below), which may only be empty.

A project with a `cloudflare.config.ts`, which the `cf` CLI builds, is
deployed as `cf deploy` deploys it: `celeirod deploy` runs `cf build` (not
with `--prebuilt`), then reads the Build Output it writes
(`.cloudflare/output/v1/workers/default/`): `worker.config.json`, the code
in `bundle/`, uploaded as it is, and the files in `assets/`. Its bindings
(`env`, each `{ "type": "kv" }`, `"d1"`, `"durable-object"`, ...), `exports`,
`triggers` and `domains` mean what the same settings mean in a wrangler
config, and the same are refused or ignored. Only the default Worker is
deployed.

The config is the directory's `wrangler.jsonc` or `wrangler.json`, or the one
its `.wrangler/deploy/config.json` names, as wrangler deploys it: the Vite
plugin's build writes the Worker it built there, with a config of its own. A
config file passed to `-c` is read as it is.

`celeirod deploy` builds like wrangler: it runs `build.command`, then bundles
`main` with esbuild and the flags workerd's own reader uses, and the settings
wrangler passes it: `minify`, `define`, `alias`, `keep_names` (on unless
false) and `jsx_factory` / `jsx_fragment`. esbuild is `$WORKERD_ESBUILD`,
else the project's `node_modules/.bin/esbuild`, else `esbuild` on `PATH`.
`rules` by extension (`**/*.txt`) pick esbuild's loader. `"no_bundle": true`
uploads `main` as is, with every file in its directory and below whose
extension `rules` or wrangler's defaults (`.js`, `.mjs`, `.cjs`, `.wasm`,
`.txt`, `.html`, `.sql`, `.bin`) name as a module beside it, as workerd's
reader does: the chunks a framework's build leaves next to its entry. `.wasm`
imports become modules beside the bundle. A config without `main` deploys a
worker of `assets` alone, served by workerd's assets service with no Worker
behind it; it can have no bindings.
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
- **Tail Workers** (`tail_consumers`, `streaming_tail_consumers`, or
  `tailConsumers` in a Build Output) name deployed workers, which get the
  worker's events in their `tail()` handler, as workerd's `tails` and
  `streamingTails` give them. A deploy fails if one is missing; one deleted
  later is dropped with a warning.
- **Hyperdrive** (`hyperdrive: [{ binding, id }]`) binds a config of the
  cluster's, made with `celeirod hyperdrive create <id> --connection-string
  postgres://user:password@host:5432/db` (or `mysql://`), SYS or the
  dashboard. It is workerd's Hyperdrive binding: `connectionString`, `host`,
  `connect()` and the rest, with the Worker's driver reaching the database
  through a TCP service to it, as with `wrangler dev`. There is no pooling or
  query cache in front of it. The database is reached from every node, not
  through `CELEIRO_OUTBOUND_ALLOW`, since the operator named it.
- **mTLS certificates** (`mtls_certificates: [{ binding, certificate_id }]`)
  bind a client certificate uploaded with `celeirod mtls-certificate upload
  --name <id> --cert chain.pem --key key.pem`: the binding's `fetch()`
  presents it, through a network service with workerd's `tlsOptions.keypair`
  and the same outbound rules as `fetch()`.
- **Analytics Engine** (`analytics_engine_datasets: [{ binding, dataset }]`,
  the dataset defaulting to the binding name) is workerd's
  `writeDataPoint()`. workerd posts each point to a service named after its
  dataset; celeiro's Worker `celeiro-analytics` keeps them in a SQLite Durable
  Object per dataset (in the bucket, as any object), for 92 days. Query them
  through SYS (`env.SYS.analytics.query(sql)`) or the dashboard in
  Cloudflare's [Analytics Engine SQL](https://developers.cloudflare.com/analytics/analytics-engine/sql-reference/):
  the same statements (`SELECT`, `SHOW TABLES`, `SHOW TIMEZONES`), functions
  (`quantileExactWeighted`, `topK`, `argMax`, `toStartOfInterval`,
  `formatDateTime` with timezones, ...), column names and types, and the
  formats `JSON`, `JSONEachRow` and `TabSeparated`, so a query written for
  Cloudflare runs unchanged. celeiro translates it to SQLite
  (`config/analytics_sql.js`, tested with `node --test
  crates/celeiro-runtime/src/config/`). The columns are `dataset`,
  `timestamp`, `_sample_interval` (always 1: nothing is sampled), `index1`,
  `blob1`..`blob20` and `double1`..`double20`. Differences: `lowerUTF8` and
  `upperUTF8` change ASCII letters only, and `hex()` of a `double` is the hex
  of its whole number, not of its IEEE bytes.
- **Browser Run** (`browser: { binding }`) is answered by `celeiro-browser`,
  which speaks the binding's protocol to `@cloudflare/puppeteer` and
  `@cloudflare/playwright` (`puppeteer.launch(env.BROWSER)`) and hands each
  session to the cluster's browser Worker, [Kitesurf](https://github.com/cloudflare/kitesurf)
  deployed as `kitesurf` (`celeirod settings browser <worker>` names another).
  Kitesurf is a Worker: `celeirod system install browser` deploys it from
  its image and keeps it up to date ([running.md](running.md#system-workers)).
  Without it the binding answers 503. Kitesurf is experimental and runs page
  JavaScript in workerd, beside every other worker: open trusted sites only.
- **Containers** (`containers: [{ class_name, image, max_instances }]`) give
  a Durable Object class `ctx.container`, run by workerd's Docker engine on
  the node that leads the object. Nodes need `CELEIRO_DOCKER_SOCKET` and
  share Docker's host network (workerd reaches containers on ports Docker
  publishes on 127.0.0.1); each pulls the images, and the egress sidecar
  (`CELEIRO_CONTAINER_EGRESS_IMAGE`), before its generation starts. `image`
  is a registry reference: celeiro does not build Dockerfiles. workerd marks
  its Docker engine as meant for development; `max_instances` is recorded,
  not enforced.

Vars are part of a version, as on Cloudflare: strings become text bindings,
anything else JSON. Secrets belong to the worker, not a version:
deploys and rollbacks keep them, `celeirod secret put` (or SYS) changes them
without a deploy, and every node restarts the worker's generation with the new
value. Their values are kept in the bucket at `secrets/<worker>/`, never in a
manifest, and reach workerd through its environment, never its config file.
Two workers can each have a `TOKEN` of their own.

Vars can also change without a deploy, as from Cloudflare's dashboard:
`celeirod var put LIMIT 5 --json --name demo`, `env.SYS.workers.vars.put` or
the dashboard's "Add variable" store a new version, the live one with that var
changed, and make it live. Its code is copied, so rollbacks work as for any
version. The next deploy sets the vars its config has and drops the others,
unless the config has `"keep_vars": true`, as with wrangler: then the live
version's other vars stay.

Secrets are sealed at rest: their values sit in the bucket sealed with
AES-256-GCM under the cluster's data key, at `secrets/key.json`, itself sealed
by a master key that never leaves the KMS `CELEIRO_KMS` names
([running](running.md#secrets)). Reading a secret takes the bucket and the KMS:
a copy of the bucket alone holds none. Each value is sealed with the worker it
belongs to, so one moved to another worker does not open. A node unseals the
data key once and keeps it in memory; whoever runs `celeirod secret put` needs
the same KMS access as a node. A worker whose secrets do not open runs with
them `null` and the node logs an error; `celeirod secret put` starts them over.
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
- **Cache API** (`caches.default`, `caches.open()`): each worker has its
  own cache, kept by workerd on the nodes' disks and shared by them: an
  entry lives on one node, as on Cloudflare it lives in one data centre. It
  starts empty with each generation, so after any deploy to the cluster.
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

