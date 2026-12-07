# cellar

Self-hosted Cloudflare Workers: a Rust platform around the real
[workerd](https://github.com/cloudflare/workerd) runtime, with all state in an
external S3-compatible store (RustFS, MinIO, R2, AWS, ...).

- **Every node is identical.** Run one, or many behind any load balancer (or
  DNS round-robin). Nodes don't talk to a coordinator; they read S3.
- **S3 is the source of truth.** A node's local disk is a disposable cache,
  rebuilt from S3 on start.

See [docs/architecture.md](docs/architecture.md) for what workerd does and what cellar adds.

## Quick start

```sh
./scripts/fetch-workerd.sh            # pinned workerd into ./bin
cp .env.example .env                  # point at your S3 (bucket must exist)
set -a; . ./.env; set +a

cargo run -- s3-check                 # verify the backend (incl. conditional writes)
CELLAR_WORKERD_BIN=./bin/workerd cargo run -- serve

cargo run -- deploy examples/hello/worker.js --name hello --host hello.localhost
curl -H 'Host: hello.localhost' localhost:8080
```

Or with Docker: `docker compose up --build` (reads `.env`).

## Running on servers (systemd)

```sh
# binaries built for Debian trixie glibc, taken from the Docker image
docker build -t cellar:dev . && cid=$(docker create cellar:dev)
mkdir -p dist && docker cp $cid:/usr/local/bin/cellar dist/ && docker cp $cid:/usr/local/bin/workerd dist/ && docker rm $cid

deploy/install-node.sh debian@node1 my-s3.env   # repeat per node; all identical
```

`my-s3.env` holds the `CELLAR_S3_*` variables. The unit (`deploy/cellar.service`)
runs as user `cellar`, listens on `:8080`, and is restarted by systemd (workerd
dies with it).

## SYS: cellar's own API, for system Workers

The dashboard and metrics are ordinary Workers. What makes them special is a
`sys` grant, which only the CLI (S3 credentials) can give:

```sh
cellar deploy system/dash/worker.js    --name dash    --host dash.cellar.example.com    --sys admin
cellar deploy system/metrics/worker.js --name metrics --host metrics.cellar.example.com --sys read
```

A granted Worker gets `env.SYS`, a native workerd wrapped binding:

```js
await env.SYS.workers.list()                 // live manifests
await env.SYS.workers.versions("demo")       // [{ id, created_ms, main_module, live }]
await env.SYS.workers.code("demo", version)
await env.SYS.nodes.list()                   // heartbeats + counters of every node
// admin only:
await env.SYS.workers.deploy("demo", { code, hosts: ["demo.example.com"] })
await env.SYS.workers.rollback("demo", version)
await env.SYS.workers.delete("demo")

// raw HTTP, like a service binding (no JSON parsing, no throwing):
const res = await env.SYS.fetch("/workers/demo/versions")
```

Under the hood `env.SYS` is a workerd `wrapped` binding around a `service`
binding to cellar's unix socket; every method is one plain HTTP/JSON request
(`GET /workers`, `PUT /workers/<name>`, `POST /workers/<name>/rollback`,
`GET /nodes`, … — see `crates/cellar-sys/src/api.rs`).

- Workers without a grant have no `env.SYS`. A `read` grant is wired to a
  socket that refuses writes.
- Deploys made through SYS keep the target Worker's existing grant and can
  never add one, so an admin Worker can't mint new admin Workers.
- Each node writes `nodes/<node>.json` (health + per-Worker request counts
  and latency histogram) every 10 s. That's what `nodes.list()`, the metrics
  Worker and the dashboard read: no node talks to another.
- The dashboard has no login yet. Keep it on a trusted network.

Metrics: point Prometheus/VictoriaMetrics at the `metrics` Worker
(`deploy/victoriametrics-scrape.yml`). Series: `cellar_node_up`,
`cellar_requests_total{node,worker,code}`, `cellar_request_duration_seconds`
(histogram), `cellar_workerd_restarts_total`, `cellar_worker_info`, …

## Commands

| | |
|---|---|
| `cellar serve` | run a node: router on `:8080` + workerd, polls S3 for deploys |
| `cellar deploy <script> --name N --host H...` | upload a single ES module worker |
| `cellar list` / `cellar delete <name>` | manage workers |
| `cellar s3-check` | conformance check of the S3 backend |

## Layout

| crate | role |
|---|---|
| `cellar-cli` | the `cellar` binary |
| `cellar-router` | public HTTP ingress: Host → workerd unix socket |
| `cellar-runtime` | renders workerd capnp config, runs/swaps workerd generations |
| `cellar-storage` | S3 access, worker manifests, conformance checks |
| `cellar-blob` | object storage behind bindings (`Backend` trait; S3 impl) |
| `cellar-r2` | R2 bucket bindings: speaks workerd's R2 protocol |
| `cellar-kv` | KV namespace bindings: speaks workerd's KV protocol |

S3 layout: `workers/<name>/manifest.json` (pointer) and
`workers/<name>/versions/<version>/<module>` (code). Code is written before the
manifest, so a node never sees a manifest pointing at missing code.

## R2 bindings

```sh
cellar deploy worker.js --name app --host app.example.com --r2 BUCKET=photos
```

`env.BUCKET` is a full `R2Bucket`: get/head/put/delete/list, ranges,
conditionals (`onlyIf`), http/custom metadata, multipart uploads. Buckets are
shared by name across workers. Each R2 object is a plain S3 object at
`<prefix>r2/<bucket>/<key>`, so data is readable and writable with any S3 tool:

- HTTP metadata (content-type, cache-control, ...) uses native S3 headers.
- Custom metadata and `cacheExpiry` are packed into the `r2meta` user-metadata
  value (AWS caps user metadata at 2 KB; R2 allows 8 KB).
- `version` is the etag; checksums other than MD5 aren't verified or stored.
- Conditional puts are atomic: the condition is evaluated against a HEAD and
  the write is pinned to that state with `If-Match` / `If-None-Match: *`.
- Filesystem-backed stores (RustFS, MinIO) reject keys with `.`/`..` segments
  or `//`; those fail as "invalid object name". AWS and R2 accept them.

Test suite: deploy `examples/r2-test/worker.js` (see the header) and GET it.

## KV bindings

```sh
cellar deploy worker.js --name app --host app.example.com --kv CACHE=sessions
```

`env.CACHE` is a full `KVNamespace`: get (text/json/arrayBuffer/stream,
single and bulk), getWithMetadata, put (metadata, `expiration`,
`expirationTtl`), delete, list (prefix, limit, cursor). Same limits as
Cloudflare (512-byte keys, 1 KiB metadata, 25 MiB values, TTL ≥ 60s).

- Stored at `<prefix>kv/<namespace>/<encoded key>`. Keys are base32hex
  encoded (order- and prefix-preserving) and split into ≤200-char segments,
  because KV keys are often URLs and filesystem-backed stores reject `//`,
  `..` and long path segments. The value is the object body.
- Unlike Cloudflare KV, reads are strongly consistent (S3 is).
- Expired keys disappear from get/list immediately and are deleted from S3
  when next read or listed; untouched expired keys stay in S3 until then.
- `list` costs one HEAD per returned key (metadata isn't in S3 listings).
- `cacheTtl` is validated and ignored.

Test suite: `examples/kv-test/worker.js` (see the header).

## Status

Works: deploy / redeploy / delete with zero-downtime reload, multiple nodes,
workerd crash restart, clean shutdown, R2 and KV bindings.

Not yet: D1, Durable Objects, Queues, multi-module bundles, wrangler
config, secrets, WebSockets, TLS, node discovery and S3 leases, Azure Blob
backend (feasible: native conditional writes via object_store's Azure support
for cluster state; R2 and KV data need a second `cellar-blob` `Backend` impl).
