# How cellar is built

cellar runs Cloudflare's **real, unmodified workerd** and adds what Cloudflare's
own infrastructure normally provides around it: deploying, routing, storage
backends, and a control plane. The rule is to **use workerd for everything it
can do** and build only what it doesn't have.

```
            browser / curl
                  │  HTTP (Host: demo.cellar.example.com)
┌─────────────────▼───────────────────────────────────────────────────┐
│ cellar node (Rust) ─ every node identical                            │
│                                                                      │
│  router ──► workerd ◄── runtime manager (writes config.capnp,        │
│  (Host →     (Cloudflare's     starts / replaces / restarts workerd)  │
│   worker)     binary)                                                │
│               │ env.BUCKET / env.KV / env.SYS                        │
│               ▼ (unix sockets, workerd's own internal protocols)      │
│  R2 service · KV service · SYS service · heartbeat                    │
└───────────────────────────────┬──────────────────────────────────────┘
                                │ S3 API
                    ┌───────────▼───────────┐
                    │ S3 bucket (RustFS, AWS,│  all state lives here;
                    │ MinIO, …)              │  nodes keep nothing
                    └───────────────────────┘
```

## Who does what

### workerd (Cloudflare's code, used as is)

| Responsibility | Details |
|---|---|
| Running Worker code | V8 isolates, event loop, CPU/memory limits |
| Runtime APIs | `fetch`, `Request`/`Response`, streams, WebCrypto, `HTMLRewriter`, `WebSocket`, timers, Node.js compatibility (`nodejs_compat`) |
| Compatibility dates and flags | Behaviour per date is workerd's |
| The R2 JS API (`env.BUCKET`) | `get`/`put`/`head`/`list`/`delete`, conditionals, ranges, multipart, checksums: all workerd |
| The KV JS API (`env.KV`) | `get`/`put`/`list`/`getWithMetadata`/bulk get, types, validation: all workerd |
| Binding plumbing | `r2Bucket`, `kvNamespace`, `service`, `wrapped` bindings; internal extension modules |
| Serving HTTP to Workers | One listening unix socket per Worker |

### cellar (this repository)

| Responsibility | Crate | Why workerd doesn't do it |
|---|---|---|
| Deploys, versions, rollback | `cellar-storage`, `cellar-cli` | workerd only reads a config file |
| Turning S3 state into workerd config, zero-downtime reloads, crash restarts | `cellar-runtime` | workerd has no reload or admin API |
| Public HTTP: Host → Worker, `cf-connecting-ip`, `cf-cellar-node` | `cellar-router` | workerd only knows its own sockets |
| **Backend** of R2: workerd's internal R2 protocol, stored as plain S3 objects | `cellar-r2`, `cellar-blob` | on Cloudflare, R2's servers answer here |
| **Backend** of KV: workerd's internal KV protocol, TTLs, key encoding | `cellar-kv`, `cellar-blob` | on Cloudflare, KV's servers answer here |
| SYS: cellar's own API (server, the `env.SYS` JS wrapper, read/admin grants) | `cellar-sys`, `cellar-runtime/src/sys.js` | Cloudflare has no such binding |
| Node heartbeats and request stats | `cellar-router`, `cellar-sys` | workerd has no metrics |
| Packaging: Docker image, systemd unit | `Dockerfile`, `deploy/` | — |

Note the line: for R2 and KV, **the API your code calls is workerd's**; cellar
only answers the requests workerd makes behind it. SYS is the one binding where
cellar also writes the JS API, because Cloudflare has no equivalent.

### Ordinary Workers on top

Nothing about these is special except a `--sys` grant.

| Worker | Uses |
|---|---|
| `system/dash` | `env.SYS` (admin): dashboard, versions, rollback |
| `system/metrics` | `env.SYS` (read): Prometheus text for the whole cluster |
| `examples/demo` | `env.KV`, `env.FILES` (R2) |

## Why doesn't workerd talk to S3 directly?

It can't. workerd's `r2Bucket` and `kvNamespace` bindings don't speak the S3
API: they speak Cloudflare's **internal** protocols. For R2 that is JSON in a
`cf-r2-request` header with metadata-prefixed bodies; for KV it is a small
REST protocol with `CF-KV-Metadata` headers. workerd has no S3 client, no
SigV4 request signing and no place for S3 credentials. On Cloudflare, those
requests go to R2's and KV's own servers. In cellar, they go to cellar's
services, which translate them to S3:

```
env.BUCKET.put("a.txt", …)
  → workerd: PUT with cf-r2-request {"method":"put",…}   (unix socket)
  → cellar-r2: validate, map metadata, conditional checks
  → S3: PutObject r2/<bucket>/a.txt (If-Match / If-None-Match)
```

The translation layer is also where the semantics S3 lacks get built: KV
expiration and metadata, R2 conditional operations made atomic, keys that
filesystem-backed stores reject. Keeping it outside workerd also means S3
credentials never enter the process running user code, and a Worker can only
reach the buckets and namespaces it is bound to.

A Worker *can* still call any S3 endpoint itself with `fetch()` and its own
signing code. That is just an HTTP client, not the R2 binding.

## Is "everything in the bucket" the same as Cloudflare?

The idea is the same (machines that run Workers are disposable; state lives in
storage services), but the storage underneath is simpler:

| State | Cloudflare | cellar |
|---|---|---|
| Worker code and config | Internal global config store, pushed to every edge | `workers/` in the bucket, polled by every node |
| R2 objects | R2 (object storage) | Plain S3 objects under `r2/<bucket>/`, readable with any S3 tool |
| KV | Separate KV service with edge caching; eventually consistent (up to ~60 s) | Objects under `kv/<namespace>/`; strongly consistent (read-your-writes across nodes) but one S3 round trip per read, no edge cache |
| Node health and stats | Internal telemetry | `nodes/<node>.json` heartbeats |
| Durable Objects, D1, Queues | Separate services (SQLite-based storage, queues) | Not built yet; planned on the same bucket |

So it's one bucket for everything instead of a separate system per product.
That's easier to run and back up, and KV is more consistent than Cloudflare's.
The cost is latency: every storage call is an S3 request, so S3 speed limits
storage-heavy Workers.

## What we deliberately don't use from workerd (yet)

| workerd feature | Why not yet |
|---|---|
| Durable Objects storage | workerd keeps it on local disk; it needs to live in S3 for identical nodes |
| `scheduled` / `queue` handlers | workerd has the handlers but no cron scheduler or queue backend; cellar must drive them |
| Cache API | Needs a cache service configured |
| Tail Workers | Planned, for logs |
| D1 / AI / Vectorize client APIs | workerd ships the client side; cellar would have to provide the backend, like R2/KV |
