# How celeiro is built

celeiro runs Cloudflare's **real, unmodified workerd** and adds what workerd
doesn't have: deploys with versions, reloading without downtime, routing
by hostname, its own control API (SYS), and stats. The rule is to **use
workerd for everything it can do**. Since workerd 1.20261203 that includes
storage: workerd's *cluster mode* keeps Durable Objects in an S3 bucket and
moves them between instances, and its bundled Workers build R2, KV, D1,
Queues, Cron and Workflows on top. So celeiro ships no storage code of its own.

```
              browser / curl
                    │ HTTP (Host: demo.celeiro.example.com)
┌───────────────────▼──────────────────────────────────────────────┐
│ node (all identical)                                             │
│                                                                  │
│  celeiro router ──► workerd ◄── celeiro runtime (renders config,    │
│  (Host → Worker)     │           swaps generations)              │
│                      │ user Workers + bundled r2/kv/d1/queues/cron│
│                      │                                           │
│  celeiro SYS ◄────────┤ env.SYS (unix socket)                     │
│  celeiro heartbeat    │                                           │
└──────────┬───────────┼─────────────────────────┬─────────────────┘
           │ workers/  │ workerd/ (leases,       │ :7400/7401
           │ nodes/    │ objects, R2, KV blobs)  │ Durable Object requests
           ▼           ▼                         ▼ to the node running them
      ┌─────────────────────────┐          other nodes
      │ S3 bucket (RustFS, AWS, │
      │ MinIO, R2, …)           │
      └─────────────────────────┘
```

## Who does what

### workerd (Cloudflare's code, used as is)

| Responsibility | Details |
|---|---|
| Running Worker code | V8 isolates, event loop, limits |
| Runtime APIs | `fetch`, streams, WebCrypto, `HTMLRewriter`, WebSocket, timers, `nodejs_compat`, … |
| Compatibility dates and flags | Behaviour per date is workerd's |
| Every binding's JS API | `env.FILES` (R2), `env.KV`, Durable Object stubs and `ctx.storage`, `env.DB` (D1), `env.JOBS.send()`, the `queue()` and `scheduled()` handlers, `env.LIMITER.limit()`, Workflows |
| **The storage behind them** | Bundled Workers `/workerd/r2.js`, `kv.js`, `d1.js`, `queues.js`, `cron.js`, `ratelimit.js`, `workflows.js` (one engine per worker with Workflows) |
| **Cluster** | Each Durable Object runs on one instance (its leader, claimed in the bucket); others forward to it; a stopping instance hands its objects to peers; a dead one's are taken over when its lease expires; alarms are adopted |
| Object storage in the bucket | `bucket` services, an HTTP API over S3 (or GCS) with conditional writes |

### celeiro (this repository)

| Responsibility | Crate | Why workerd doesn't do it |
|---|---|---|
| Deploys, versions, rollback, from a worker's own `wrangler.jsonc` | `celeiro-storage`, `celeiro-cli` | workerd's own deploys (`workerd deploy`) are read only at startup, and can't have bindings yet |
| Secrets per worker, kept across deploys | `celeiro-storage`, `celeiro-runtime` | workerd reads secrets from its environment; something has to put them there on every node |
| Turning manifests into one workerd config, identical on every node; zero-downtime reloads; crash restarts | `celeiro-runtime` | workerd reads a config file once |
| Public HTTP: Host → Worker, `cf-connecting-ip`, `cf-celeiro-node` | `celeiro-router` | workerd binds fixed sockets per config |
| SYS: celeiro's own API (server, the `env.SYS` JS wrapper, read/admin grants) | `celeiro-sys`, `celeiro-runtime/src/config/sys.js` | Cloudflare has no such binding |
| Node heartbeats and request stats | `celeiro-router`, `celeiro-sys` | workerd has no metrics of this kind |
| Counting workerd's traces (invocations, KV/R2/D1/queue calls) into metrics; storage per database, namespace and bucket | `celeiro-sys` | workerd exports spans (`tracing.otlp`) but keeps no counters |
| Cluster settings: address, ports, key (generated into the bucket) | `celeiro-cli` | — |
| Packaging: Docker image, systemd unit | `Dockerfile`, `deploy/` | — |

SYS is the one binding where celeiro writes the JS API, because Cloudflare has
no equivalent. Everywhere else celeiro only writes config.

### Ordinary Workers on top

Nothing about these is special except a `--sys` grant.

| Worker | Uses |
|---|---|
| `system/dash` | `env.SYS` (admin): dashboard, versions, rollback |
| `examples/demo` | a Durable Object, D1, R2, KV, a queue and a cron trigger |

## Generations and the cluster

Every node polls `workers/` every 2 s. When the set of workers changes it
renders a new config, starts a new workerd process (a *generation*) next to the
running one, waits until it holds its cluster lease (`GET /ready`) and has
opened every Worker socket, points the router at it, and sends the old one
SIGTERM. The old process finishes its requests and hands its Durable Objects
to peers, the new generation among them, before it exits. The two generations
use the two cluster ports in turn.

Because all nodes render the same config from the same manifests, they
satisfy workerd's rule that cluster instances have identical configuration.
For a few seconds after a deploy, nodes run different versions, which workerd
allows as a rolling upgrade.

## Did workerd always talk to S3?

No. Before cluster mode, workerd's `r2Bucket` and `kvNamespace` bindings
only spoke Cloudflare's internal protocols to some HTTP service, Durable
Objects lived on one machine's disk, and there was no D1 or Queues backend.
celeiro used to implement the R2 and KV protocols itself, translating to S3.
Since workerd 1.20261203 those protocols are answered by workerd's own bundled
Workers, which store everything in the cluster's bucket, so celeiro dropped
its versions (about 2,500 lines). The bucket's credentials are now given to
workerd, which reads the same variables as celeiro (`AWS_*`, `GOOGLE_APPLICATION_CREDENTIALS` and `GCE_METADATA_HOST`, or `AZURE_*`). User code still can't read them: no binding exposes the environment.

## Is "everything in the bucket" the same as Cloudflare?

The idea is the same: the machines running Workers are disposable, and state
lives in storage they share. Cloudflare runs a separate system per product.
Here, everything is one bucket, with Durable Objects as the building block,
much as Cloudflare builds D1 and Queues on Durable Objects internally.

| State | Cloudflare | celeiro |
|---|---|---|
| Worker code and config | Internal config store, pushed to every location | `workers/` in the bucket, polled by every node |
| R2 objects | R2 | Plain objects under `workerd/services/r2/<bucket>/`, readable with any S3 tool |
| KV | Separate service, cached at each location, eventually consistent (~60 s) | A Durable Object per namespace (blobs in the bucket); each node caches reads for `cacheTtl`, so also eventually consistent (60 s by default) |
| Durable Objects | Storage replicated within a region | SQLite on the leading node, shipped to the bucket; another node takes over on failure |
| D1, Queues, Cron, Workflows | Built on Durable Objects | Built on Durable Objects |
| Rate limiting | Counted per location | Counted per node, in memory |
| Node health and stats | Internal telemetry | `nodes/<node>.json` heartbeats |

Trade-offs: one bucket is easy to run and back up. A crashed node's Durable
Objects are unreachable for up to about 20 s until its lease expires. Each KV
namespace, D1 database and queue shard has one object's throughput. Storage
speed is bounded by your S3.

## Not used yet

| workerd feature | Notes |
|---|---|
| Secrets Store | `/workerd/secrets-store.js` ships; per-Worker secrets (`celeiro secret`) are text bindings from the environment instead |
| Cache API | `cache` services; in a cluster, shared across instances |
| Tracing / logs | celeiro counts workerd's spans; exporting them to a collector of yours is not wired |
| Static assets | `assets` services |

## Bucket layout

`workers/<name>/manifest.json` (pointer), `workers/<name>/versions/<version>/`
(code and manifest), `hosts/<host>` (which worker owns a hostname),
`nodes/<node>.json` (heartbeats), `secrets/<worker>/` (secret values),
`cluster/key`, and `workerd/` (workerd's own
state: leases, Durable Objects, R2 objects, KV blobs, alarms). Code is written
before the manifest, so a node never sees a manifest pointing at missing code.

## Crates

| crate | role |
|---|---|
| `celeiro-cli` | the `celeiro` binary |
| `celeiro-router` | public HTTP ingress: Host → workerd unix socket; request stats |
| `celeiro-runtime` | renders workerd's config, runs/swaps workerd generations in its cluster |
| `celeiro-storage` | bucket access (S3, Cloud Storage or Azure Blob), worker manifests, conformance checks |
| `celeiro-sys` | the SYS API, node heartbeats, the trace collector and the bucket inventory |
| `celeiro-ops` | the ops port: `/livez`, `/readyz` and `/metrics` |
