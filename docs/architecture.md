# Architecture

celeiro runs workerd unmodified and adds what workerd lacks: versioned
deploys, reloads without downtime, routing by hostname, a control API (SYS)
and metrics. Storage is workerd's: its cluster mode keeps Durable Objects in a
bucket and moves them between instances, and its bundled Workers build R2,
KV, D1, Queues, Cron and Workflows on them. celeiro has no storage code.

```
                 clients
                    │ HTTP, Host: app.example.com
┌───────────────────▼─────────────────────────────────────────────┐
│ node (every node is the same)                                   │
│                                                                 │
│  router ─────────► workerd ◄──────── runtime                    │
│  (Host → Worker)     │               (renders config,           │
│                      │                swaps generations)        │
│                      │ user Workers, bundled r2/kv/d1/queues…   │
│  SYS API ◄───────────┤ env.SYS (unix socket)                    │
│  heartbeat           │                                          │
└───────┬──────────────┼──────────────────────────┬───────────────┘
        │ workers/     │ workerd/ (leases,        │ TCP 7400/7401:
        │ nodes/       │ objects, R2, KV blobs)   │ calls to the node
        ▼              ▼                          ▼ leading an object
   ┌──────────────────────────┐              other nodes
   │ bucket (S3, GCS, Azure)  │
   └──────────────────────────┘
```

## Who does what

### workerd

| Responsibility | Details |
|---|---|
| Running Worker code | V8 isolates, event loop, limits |
| Runtime APIs | `fetch`, streams, WebCrypto, `HTMLRewriter`, WebSocket, timers, `nodejs_compat` |
| Compatibility dates and flags | as workerd defines them |
| Every binding's JS API | R2, KV, Durable Object stubs and `ctx.storage`, D1, queue `send()` and `queue()` handlers, `scheduled()`, rate limits, Workflows |
| The storage behind them | bundled Workers `/workerd/r2.js`, `kv.js`, `d1.js`, `queues.js`, `cron.js`, `ratelimit.js`, `workflows.js` (one engine per worker with Workflows) |
| Cluster | each Durable Object runs on one instance (its leader, claimed in the bucket); others forward to it; a stopping instance hands its objects to peers; a dead one's are taken over when its lease expires; alarms are adopted |
| The bucket | `bucket` services over S3, GCS or Azure Blob, with conditional writes |

### celeiro

| Responsibility | Crate | Why workerd does not |
|---|---|---|
| Deploys, versions, rollback, from a worker's `wrangler.jsonc` | `celeiro-storage`, `celeiro-cli` | `workerd deploy` is read only at startup and refuses most bindings |
| Secrets per worker, sealed in the bucket | `celeiro-storage`, `celeiro-runtime` | workerd reads secrets from its environment; something must put them there on every node |
| One workerd config from all manifests, identical on every node; reloads; crash restarts | `celeiro-runtime` | workerd reads its config once |
| Public HTTP: Host → Worker, `cf-connecting-ip`, `cf-celeiro-node` | `celeiro-node` (`router`) | workerd binds fixed sockets per config |
| SYS: the API, the `env.SYS` wrapper, read and admin grants | `celeiro-node` (`sys/`), `celeiro-runtime/src/config/sys.js` | no Cloudflare equivalent |
| Heartbeats, request stats, counters from workerd's traces, storage inventory | `celeiro-node` | workerd exports spans (`tracing.otlp`), keeps no counters |
| Cluster settings: address, ports, key (generated into the bucket) | `celeiro-cli` | |
| Packaging: Docker image, systemd unit | `Dockerfile`, `deploy/` | |

SYS is the only binding whose JS celeiro writes. Everywhere else celeiro
writes config.

### Workers on top

Ordinary Workers; `system/api` has a `--sys admin` grant, `system/dash` a `read` one.

| Worker | Uses |
|---|---|
| `system/api` | `env.SYS`, D1: logins, and Cloudflare's API paths for the CLI and the dashboard ([api.md](api.md)) |
| `system/dash` | a service binding to `api`, D1, a cron: the dashboard and its request history |
| `examples/demo` | a Durable Object, D1, R2, KV, a queue, a cron trigger |

## Generations and the cluster

Every node reads `cluster/generation` every 2 s (`CELEIRO_POLL_INTERVAL`),
with `If-None-Match`, so a tick without a change costs one request. Every
write that changes what nodes serve (a deploy, a rollback, a delete, a
secret, a var, a Hyperdrive config, an mTLS certificate, the cluster's
settings) gives that object a new value once it is done. Then, and every
60 s regardless, the node lists `workers/` one level deep and reads each
manifest. When the set of workers changes, it renders a new config and starts
a new workerd process, a generation, beside the running one. Once the new one
holds its cluster lease (`GET /ready`) and has opened every Worker socket, the
router switches to it and the old one gets SIGTERM: it finishes its requests
and hands its Durable Objects to peers, the new generation included, then
exits. Generations use the two cluster ports in turn.

A node that already serves waits its turn before it starts the generation:
its place by name among the live nodes (from their heartbeats), spread over
`CELEIRO_SWAP_SPREAD` (10 s), counted from the first change it sees. Changes
seen meanwhile go into the same generation. So nodes swap one after another,
and Durable Objects move off one node at a time rather than off all at once.
A node that serves nothing (it just started, or its workerd crashed) or takes
a new workerd starts at once.

All nodes render the same config from the same manifests, which satisfies
workerd's rule that cluster instances share one configuration. For about
`CELEIRO_SWAP_SPREAD` after a deploy, nodes run different versions; workerd
allows this as a rolling upgrade.

workerd refuses a whole config if one Worker fails to start: a module it
cannot find, an exception at the top level. So when a generation fails, the
node starts its Workers once more outside the cluster, with workerd's
structured logging and the bucket services on local disk, to learn which
ones workerd names (`service <name>: ...`), and starts the generation again
without them. A refused version is replaced by the version the live
generation serves, so a broken deploy leaves the previous version up; a node
that served none, such as a fresh one, leaves the worker out, and with it
any worker whose Durable Object bindings need it. The refused version stays
out until another is deployed. Each node reports what it refuses in its
heartbeat: `celeirod list`, the dashboard and
`celeiro_node_workers_refused` show it. A failure workerd names no Worker
for keeps the live generation, as before.

Before workerd 1.20261203, celeiro implemented the R2 and KV protocols over
S3 itself; workerd's bundled Workers replaced them. The bucket's credentials
are given to workerd in the variables it reads (`AWS_*`,
`GOOGLE_APPLICATION_CREDENTIALS`, `AZURE_*`). No binding exposes the
environment to user code.

## Compared with Cloudflare

| State | Cloudflare | celeiro |
|---|---|---|
| Worker code and config | internal store, pushed to every location | `workers/` in the bucket, polled by every node |
| R2 | R2 | objects under `workerd/services/r2/<bucket>/`, readable with any S3 tool |
| KV | separate service, cached per location, eventually consistent (~60 s) | one Durable Object per namespace, large values as blobs; each node caches reads for `cacheTtl` (60 s) |
| Durable Objects | storage replicated within a region | SQLite on the leading node, each commit uploaded to the bucket; another node takes over on failure |
| D1, Queues, Cron, Workflows | built on Durable Objects | built on Durable Objects |
| Rate limits | counted per location | counted per node, in memory |
| Node health and stats | internal | `nodes/<node>.json` heartbeats |

One bucket is simple to run, and [backups](backup.md) are copies of it, as
of one instant. A crashed node's Durable Objects are
unreachable for up to 20 s, until its lease expires. Each KV namespace, D1
database and queue shard has one object's throughput. The store bounds
storage speed.

## Not used yet

| workerd feature | Notes |
|---|---|
| Cache API | `cache` services, shared across instances in a cluster |
| Exporting traces | celeiro holds `tracing.otlp` to count spans; forwarding them to your collector is not wired |

## Bucket layout

| Key | What |
|---|---|
| `workers/<name>/manifest.json` | the live version (a pointer) |
| `workers/<name>/versions/<version>/` | code, modules, assets and manifest of each version; a delete takes them all |
| `deleted/<name>` | a deleted worker's name, which a create-only deploy refuses: its Durable Objects stay |
| `hosts/<host>` | the worker owning a hostname |
| `secrets/key.json`, `secrets/<worker>/` | the sealed data key; each worker's sealed secrets |
| `nodes/<node>.json` | heartbeats |
| `cluster/key` | the cluster key |
| `cluster/generation` | a new value on every write that changes what nodes serve |
| `cluster/inventory.json` | the last storage listing |
| `workerd/` | workerd's own: leases, Durable Objects, R2 objects, KV blobs, alarms |

Code is written before the manifest, so a node never reads a manifest whose
code is missing.

## Crates

| Crate | Role |
|---|---|
| `celeiro-cli` | the `celeiro` binary |
| `celeiro-runtime` | renders workerd's config; runs and swaps generations |
| `celeiro-storage` | bucket access, manifests, `wrangler.jsonc`, secrets, conformance checks |
| `celeiro-node` | what each node serves: ingress, Host → workerd unix socket (`router`); SYS API, heartbeats, trace collector, bucket inventory (`sys`); the ops port, `/livez` and `/readyz` (`ops`); node counters (`stats`); the metrics and OTLP export (`metrics`, `otlp`) |
